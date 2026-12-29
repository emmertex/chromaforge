//! [`PsdBuilder`]: construct PSD/PSB files from pixel buffers.
//!
//! The builder never composites. Supply the merged image with
//! [`PsdBuilder::composite`]; otherwise a white placeholder is written and
//! resource 1057 records `has_real_merged_data = false`.

use crate::blend::BlendMode;
use crate::compression::Compression;
use crate::error::{PsdError, Result};
use crate::file::{GlobalLayerMask, LayerInfoPlacement, PsdFile};
use crate::header::{ColorMode, Header, PSD_MAX_SIDE, Version};
use crate::image_data::ImageData;
use crate::io::encode_legacy_name;
use crate::layer::{BlendingRanges, ChannelData, LayerFlags, LayerInfo, LayerMask, LayerRecord, MaskData, Rect};
use crate::resources::{ImageResource, ResolutionInfo, ids, version_info_resource};
use crate::tagged::{SectionType, TaggedBlock};

/// Interleaved pixel data with alpha. CMYK values are *ink amounts*
/// (0 = no ink); the builder stores them inverted as Photoshop does.
#[derive(Debug, Clone, PartialEq)]
pub enum PixelData {
    /// RGBA, 8-bit.
    Rgba8(Vec<u8>),
    /// RGBA, 16-bit.
    Rgba16(Vec<u16>),
    /// Gray + alpha, 8-bit.
    GrayA8(Vec<u8>),
    /// Gray + alpha, 16-bit.
    GrayA16(Vec<u16>),
    /// CMYK ink + alpha, 8-bit.
    Cmyka8(Vec<u8>),
    /// CMYK ink + alpha, 16-bit.
    Cmyka16(Vec<u16>),
}

impl PixelData {
    fn mode_depth(&self) -> (ColorMode, u16) {
        match self {
            PixelData::Rgba8(_) => (ColorMode::Rgb, 8),
            PixelData::Rgba16(_) => (ColorMode::Rgb, 16),
            PixelData::GrayA8(_) => (ColorMode::Grayscale, 8),
            PixelData::GrayA16(_) => (ColorMode::Grayscale, 16),
            PixelData::Cmyka8(_) => (ColorMode::Cmyk, 8),
            PixelData::Cmyka16(_) => (ColorMode::Cmyk, 16),
        }
    }
    /// Samples per pixel including alpha.
    fn spp(&self) -> usize {
        // every mode of a PixelData has a fixed number of colour channels
        usize::from(self.mode_depth().0.color_channels().unwrap_or(4)) + 1
    }
    fn len(&self) -> usize {
        match self {
            PixelData::Rgba8(v) | PixelData::GrayA8(v) | PixelData::Cmyka8(v) => v.len(),
            PixelData::Rgba16(v) | PixelData::GrayA16(v) | PixelData::Cmyka16(v) => v.len(),
        }
    }
    /// Planar big-endian plane for interleaved component `c`, as stored
    /// (CMYK inverted).
    fn plane(&self, c: usize, n: usize) -> Vec<u8> {
        let spp = self.spp();
        let invert = self.mode_depth().0 == ColorMode::Cmyk && c < 4;
        match self {
            PixelData::Rgba8(v) | PixelData::GrayA8(v) | PixelData::Cmyka8(v) => {
                (0..n).map(|i| if invert { 255 - v[i * spp + c] } else { v[i * spp + c] }).collect()
            }
            PixelData::Rgba16(v) | PixelData::GrayA16(v) | PixelData::Cmyka16(v) => (0..n)
                .flat_map(|i| {
                    let s = v[i * spp + c];
                    (if invert { 65535 - s } else { s }).to_be_bytes()
                })
                .collect(),
        }
    }
    fn alpha_is_opaque(&self, n: usize) -> bool {
        let spp = self.spp();
        match self {
            PixelData::Rgba8(v) | PixelData::GrayA8(v) | PixelData::Cmyka8(v) => (0..n).all(|i| v[i * spp + spp - 1] == 255),
            PixelData::Rgba16(v) | PixelData::GrayA16(v) | PixelData::Cmyka16(v) => (0..n).all(|i| v[i * spp + spp - 1] == 65535),
        }
    }

    fn composite_plane(&self, c: usize, n: usize) -> Vec<u8> {
        // Photoshop stores transparent RGB composites against white; layer channels stay straight,
        // and so do Gray and CMYK composites here (see `PsdBuilder::composite`).
        match self {
            Self::Rgba8(v) if c < 3 => v
                .as_chunks::<4>()
                .0
                .iter()
                .take(n)
                .map(|p| {
                    let (color, alpha) = (u32::from(p[c]), u32::from(p[3]));
                    if alpha == 0 { p[c] } else { ((color * alpha + 127) / 255 + 255 - alpha) as u8 }
                })
                .collect(),
            Self::Rgba16(v) if c < 3 => v
                .as_chunks::<4>()
                .0
                .iter()
                .take(n)
                .flat_map(|p| {
                    let (color, alpha) = (u32::from(p[c]), u32::from(p[3]));
                    let value = if alpha == 0 { p[c] } else { ((color * alpha + 32767) / 65535 + 65535 - alpha) as u16 };
                    value.to_be_bytes()
                })
                .collect(),
            _ => self.plane(c, n),
        }
    }
}

/// A layer mask given as 8-bit samples.
#[derive(Debug, Clone, PartialEq)]
pub struct MaskSpec {
    /// Mask rectangle in document coordinates.
    pub rect: Rect,
    /// `rect.width × rect.height` samples (0 = hidden, 255 = shown).
    pub data: Vec<u8>,
    /// Value outside the rectangle.
    pub default_color: u8,
    /// Mask disabled.
    pub disabled: bool,
}

/// A raster layer.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerSpec {
    /// Name (written both as legacy Pascal name and `luni`).
    pub name: String,
    /// Left edge.
    pub left: i32,
    /// Top edge.
    pub top: i32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
    /// Pixels (must match the builder's color mode and depth).
    pub pixels: PixelData,
    /// Blend mode.
    pub blend_mode: BlendMode,
    /// Opacity 0..=255.
    pub opacity: u8,
    /// Fill opacity (`iOpa`), if not 255.
    pub fill_opacity: Option<u8>,
    /// Visible.
    pub visible: bool,
    /// Clipped to the layer below.
    pub clipping: bool,
    /// Optional user mask.
    pub mask: Option<MaskSpec>,
    /// Additional blocks appended verbatim.
    pub extra_blocks: Vec<TaggedBlock>,
}

impl LayerSpec {
    /// A visible normal layer at full opacity.
    pub fn new(name: impl Into<String>, left: i32, top: i32, width: u32, height: u32, pixels: PixelData) -> Self {
        LayerSpec {
            name: name.into(),
            left,
            top,
            width,
            height,
            pixels,
            blend_mode: BlendMode::Normal,
            opacity: 255,
            fill_opacity: None,
            visible: true,
            clipping: false,
            mask: None,
            extra_blocks: Vec::new(),
        }
    }
}

/// A group (folder).
#[derive(Debug, Clone, PartialEq)]
pub struct GroupSpec {
    /// Name.
    pub name: String,
    /// Blend mode (default pass-through).
    pub blend_mode: BlendMode,
    /// Opacity.
    pub opacity: u8,
    /// Visible.
    pub visible: bool,
    /// Open (expanded) in the layers panel.
    pub open: bool,
}

impl GroupSpec {
    /// A visible, open, pass-through group.
    pub fn new(name: impl Into<String>) -> Self {
        GroupSpec { name: name.into(), blend_mode: BlendMode::PassThrough, opacity: 255, visible: true, open: true }
    }
}

#[derive(Debug, Clone)]
enum Entry {
    Layer(LayerSpec),
    GroupStart,
    GroupEnd(GroupSpec),
}

/// Builds [`PsdFile`]s. Layers are pushed bottom-to-top.
#[derive(Debug, Clone)]
pub struct PsdBuilder {
    width: u32,
    height: u32,
    color_mode: ColorMode,
    depth: u16,
    version: Version,
    compression: Compression,
    entries: Vec<Entry>,
    open_groups: Vec<GroupSpec>,
    composite: Option<PixelData>,
    resources: Vec<ImageResource>,
    large_if_needed: bool,
    /// Most bytes a version 1 layer and mask section can hold (lowered by tests).
    section_limit: u64,
}

impl PsdBuilder {
    /// An 8-bit RGB PSD using RLE compression.
    pub fn new(width: u32, height: u32) -> Self {
        PsdBuilder {
            width,
            height,
            color_mode: ColorMode::Rgb,
            depth: 8,
            version: Version::Psd,
            compression: Compression::Rle,
            entries: Vec::new(),
            open_groups: Vec::new(),
            composite: None,
            resources: Vec::new(),
            large_if_needed: false,
            section_limit: u64::from(u32::MAX),
        }
    }
    /// Sets the color mode (RGB, Grayscale or CMYK).
    pub fn color_mode(mut self, mode: ColorMode) -> Self {
        self.color_mode = mode;
        self
    }
    /// Sets the depth (8 or 16).
    pub fn depth(mut self, depth: u16) -> Self {
        self.depth = depth;
        self
    }
    /// Sets PSD or PSB.
    pub fn version(mut self, v: Version) -> Self {
        self.version = v;
        self
    }
    /// Writes a PSB instead of a PSD when version 1 cannot hold the document: a side of the
    /// canvas, a layer or a mask over [`PSD_MAX_SIDE`], or layer data over the 4 GiB its
    /// section length can count. Name the file after the built header's version.
    pub fn large_document_if_needed(mut self) -> Self {
        self.large_if_needed = true;
        self
    }
    /// Sets the compression used for all channels and the merged image.
    pub fn compression(mut self, c: Compression) -> Self {
        self.compression = c;
        self
    }
    /// Adds a resolution resource.
    pub fn resolution(mut self, dpi: f64) -> Self {
        self.resources.push(ImageResource::new(ids::RESOLUTION_INFO, ResolutionInfo::from_dpi(dpi).to_bytes()));
        self
    }
    /// Adds an ICC profile resource.
    pub fn icc_profile(mut self, icc: Vec<u8>) -> Self {
        self.resources.push(ImageResource::new(ids::ICC_PROFILE, icc));
        self
    }
    /// Adds an arbitrary image resource.
    pub fn resource(mut self, r: ImageResource) -> Self {
        self.resources.push(r);
        self
    }
    /// Pushes a layer above the previous one.
    pub fn push_layer(&mut self, spec: LayerSpec) -> &mut Self {
        self.entries.push(Entry::Layer(spec));
        self
    }
    /// Opens a group; subsequent layers go inside until [`Self::end_group`].
    pub fn begin_group(&mut self, spec: GroupSpec) -> &mut Self {
        self.entries.push(Entry::GroupStart);
        self.open_groups.push(spec);
        self
    }
    /// Closes the innermost open group.
    pub fn end_group(&mut self) -> Result<&mut Self> {
        let g = self.open_groups.pop().ok_or_else(|| PsdError::invalid("end_group without begin_group"))?;
        self.entries.push(Entry::GroupEnd(g));
        Ok(self)
    }
    /// Supplies the merged composite (straight samples, same format as layers, full canvas).
    /// Partly transparent RGB is stored against white, quantized at the document depth; a fully
    /// transparent pixel keeps its colour, so give it white for a reader that ignores alpha to
    /// show white, as Photoshop's files do. Gray and CMYK
    /// composites with alpha are stored straight (not matted against white as Photoshop would):
    /// a test that reads them as a Photoshop merged image has to allow for that.
    pub fn composite(&mut self, pixels: PixelData) -> &mut Self {
        self.composite = Some(pixels);
        self
    }

    fn color_channels(&self) -> Result<usize> {
        let supported = matches!(self.color_mode, ColorMode::Rgb | ColorMode::Grayscale | ColorMode::Cmyk);
        match self.color_mode.color_channels().filter(|_| supported) {
            Some(n) => Ok(usize::from(n)),
            None => Err(PsdError::Unsupported(format!("builder color mode {:?}", self.color_mode))),
        }
    }

    fn check_pixels(&self, p: &PixelData, n: usize) -> Result<()> {
        if p.mode_depth() != (self.color_mode, self.depth) {
            return Err(PsdError::invalid(format!("pixel format {:?} does not match document {:?}/{}", p.mode_depth(), self.color_mode, self.depth)));
        }
        let samples = n.checked_mul(p.spp()).ok_or(PsdError::LimitExceeded("pixel buffer size overflow"))?;
        if p.len() != samples {
            return Err(PsdError::invalid(format!("pixel buffer has {} samples, expected {samples}", p.len())));
        }
        Ok(())
    }

    fn channel(&self, id: i16, plane: &[u8], w: usize, h: usize, version: Version) -> Result<ChannelData> {
        ChannelData::encode(id, self.compression, plane, w, h, self.depth, version)
    }

    fn empty_channels(&self, cc: usize, version: Version) -> Result<Vec<ChannelData>> {
        let mut v = vec![self.channel(-1, &[], 0, 0, version)?];
        for c in 0..cc {
            v.push(self.channel(c as i16, &[], 0, 0, version)?);
        }
        Ok(v)
    }

    fn layer_record(&self, spec: &LayerSpec, cc: usize, id: u32, version: Version) -> Result<LayerRecord> {
        if spec.extra_blocks.iter().any(TaggedBlock::is_foreign_order) {
            return Err(PsdError::invalid(format!("layer {:?}: a little-endian block cannot go into a PSD", spec.name)));
        }
        let rect = Rect::from_xywh(spec.left, spec.top, spec.width, spec.height);
        if rect.width() != i64::from(spec.width) || rect.height() != i64::from(spec.height) {
            return Err(PsdError::LimitExceeded("layer rectangle does not fit in 32-bit coordinates"));
        }
        let (w, h) = rect.size()?;
        let n = w.checked_mul(h).ok_or(PsdError::LimitExceeded("layer size overflow"))?;
        self.check_pixels(&spec.pixels, n)?;
        let mut channels = vec![self.channel(-1, &spec.pixels.plane(cc, n), w, h, version)?];
        for c in 0..cc {
            channels.push(self.channel(c as i16, &spec.pixels.plane(c, n), w, h, version)?);
        }
        let mut mask = MaskData::None;
        if let Some(m) = &spec.mask {
            let (mw, mh) = m.rect.size()?;
            if mw.checked_mul(mh) != Some(m.data.len()) {
                return Err(PsdError::invalid("mask buffer size mismatch"));
            }
            let plane: Vec<u8> =
                if self.depth == 16 { m.data.iter().flat_map(|&v| (u16::from(v) * 257).to_be_bytes()).collect() } else { m.data.clone() };
            channels.push(self.channel(-2, &plane, mw, mh, version)?);
            let flags = if m.disabled { LayerMask::FLAG_DISABLED } else { 0 };
            mask = MaskData::Mask(LayerMask::new(m.rect, m.default_color, flags));
        }
        let mut flags = LayerFlags(0);
        flags.set_hidden(!spec.visible);
        let mut blocks = vec![TaggedBlock::unicode_name(&spec.name), TaggedBlock::layer_id(id)];
        if let Some(f) = spec.fill_opacity {
            blocks.push(TaggedBlock::fill_opacity(f));
        }
        blocks.extend(spec.extra_blocks.iter().cloned());
        Ok(LayerRecord {
            rect,
            channels,
            blend_mode: spec.blend_mode,
            opacity: spec.opacity,
            clipping: u8::from(spec.clipping),
            flags,
            filler: 0,
            mask,
            blending_ranges: BlendingRanges::full(cc),
            name: encode_legacy_name(&spec.name),
            blocks,
            extra_trailing: Vec::new(),
        })
    }

    /// Whether a canvas, layer or mask side is over what a version 1 file allows.
    fn over_version_1_sides(&self) -> bool {
        let over = |w: i64, h: i64| w > i64::from(PSD_MAX_SIDE) || h > i64::from(PSD_MAX_SIDE);
        over(self.width.into(), self.height.into())
            || self.entries.iter().any(|e| match e {
                Entry::Layer(s) => over(s.width.into(), s.height.into()) || s.mask.as_ref().is_some_and(|m| over(m.rect.width(), m.rect.height())),
                _ => false,
            })
    }

    /// Whether the layer data of a version 1 `file` fits the section's 32-bit length.
    fn fits_version_1(&self, file: &PsdFile) -> bool {
        // (the length fields, mask field and block header around the layer info)
        const AROUND: u64 = 32;
        file.layer_info.as_ref().is_none_or(|info| info.unpadded_len(Version::Psd).is_ok_and(|n| n.saturating_add(AROUND) <= self.section_limit))
    }

    /// Builds the file model.
    pub fn build(&self) -> Result<PsdFile> {
        self.build_cancellable(&|| true)
    }

    /// [`Self::build`], asking `keep_going` before each layer and before the merged image are
    /// encoded: `false` stops the build with [`PsdError::Cancelled`].
    pub fn build_cancellable(&self, keep_going: &dyn Fn() -> bool) -> Result<PsdFile> {
        // The canvas limits first: everything below is sized from them.
        Header::new(self.version, self.width, self.height, 1, self.depth, self.color_mode).validate()?;
        let version = if self.large_if_needed && self.over_version_1_sides() { Version::Psb } else { self.version };
        if version == Version::Psd && (self.width > PSD_MAX_SIDE || self.height > PSD_MAX_SIDE) {
            return Err(PsdError::LimitExceeded("PSD dimensions exceed 30000; use PSB"));
        }
        let file = self.assemble(version, keep_going)?;
        if self.large_if_needed && version == Version::Psd && !self.fits_version_1(&file) {
            drop(file);
            return self.assemble(Version::Psb, keep_going);
        }
        Ok(file)
    }

    fn assemble(&self, version: Version, keep_going: &dyn Fn() -> bool) -> Result<PsdFile> {
        let check = || if keep_going() { Ok(()) } else { Err(PsdError::Cancelled) };
        if !self.open_groups.is_empty() {
            return Err(PsdError::invalid("unclosed group"));
        }
        if !matches!(self.depth, 8 | 16) {
            return Err(PsdError::Unsupported(format!("builder depth {}", self.depth)));
        }
        let cc = self.color_channels()?;
        let mut layers = Vec::new();
        for (id, e) in (1u32..).zip(self.entries.iter()) {
            check()?;
            match e {
                Entry::Layer(spec) => layers.push(self.layer_record(spec, cc, id, version)?),
                Entry::GroupStart => layers.push(LayerRecord {
                    channels: self.empty_channels(cc, version)?,
                    blending_ranges: BlendingRanges::full(cc),
                    name: b"</Layer group>".to_vec(),
                    blocks: vec![
                        TaggedBlock::unicode_name("</Layer group>"),
                        TaggedBlock::layer_id(id),
                        TaggedBlock::section_divider(SectionType::BoundingDivider, None, None),
                    ],
                    ..Default::default()
                }),
                Entry::GroupEnd(g) => {
                    let kind = if g.open { SectionType::OpenFolder } else { SectionType::ClosedFolder };
                    let mut flags = LayerFlags(0);
                    flags.set_hidden(!g.visible);
                    layers.push(LayerRecord {
                        channels: self.empty_channels(cc, version)?,
                        blend_mode: g.blend_mode,
                        opacity: g.opacity,
                        flags,
                        blending_ranges: BlendingRanges::full(cc),
                        name: encode_legacy_name(&g.name),
                        blocks: vec![
                            TaggedBlock::unicode_name(&g.name),
                            TaggedBlock::layer_id(id),
                            TaggedBlock::section_divider(kind, Some(g.blend_mode), None),
                        ],
                        ..Default::default()
                    });
                }
            }
        }

        let (w, h) = (self.width as usize, self.height as usize);
        check()?;
        let n = w.checked_mul(h).ok_or(PsdError::LimitExceeded("image size overflow"))?;
        let (real, planes, with_alpha) = match &self.composite {
            Some(p) => {
                self.check_pixels(p, n)?;
                let with_alpha = !p.alpha_is_opaque(n);
                let mut planes = Vec::new();
                for c in 0..cc + usize::from(with_alpha) {
                    planes.extend(if with_alpha { p.composite_plane(c, n) } else { p.plane(c, n) });
                }
                (true, planes, with_alpha)
            }
            None => {
                let bps = usize::from(self.depth / 8);
                // White: 0xff in RGB/gray; no ink (stored inverted as 0xff) in CMYK.
                let len = n.checked_mul(bps).and_then(|v| v.checked_mul(cc)).ok_or(PsdError::LimitExceeded("image size overflow"))?;
                let mut white = Vec::new();
                white.try_reserve_exact(len).map_err(|_| PsdError::LimitExceeded("not enough memory for the merged image"))?;
                white.resize(len, 0xff);
                (false, white, false)
            }
        };
        let channels = (cc + usize::from(with_alpha)) as u16;
        check()?;
        let header = Header::new(version, self.width, self.height, channels, self.depth, self.color_mode);
        header.validate()?;
        let image_data = ImageData::encode(self.compression, &planes, &header)?;
        let mut resources = self.resources.clone();
        resources.push(version_info_resource(real));

        let has_layers = !layers.is_empty();
        let layer_info = has_layers.then_some(LayerInfo { merged_alpha: with_alpha, layers, padding: None });
        let layer_info_placement = if has_layers && self.depth == 16 {
            LayerInfoPlacement::GlobalBlock { index: 0, signature: *b"8BIM", key: *b"Lr16", padding: None }
        } else {
            LayerInfoPlacement::Section
        };
        Ok(PsdFile {
            header,
            color_mode_data: Vec::new(),
            resources,
            layer_info,
            layer_info_placement,
            section_layer_info: None,
            global_layer_mask: has_layers.then(GlobalLayerMask::default),
            global_blocks: Vec::new(),
            layer_mask_trailing: Vec::new(),
            image_data,
        })
    }

    /// Builds and serializes.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        self.build()?.to_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layered(depth: u16) -> PsdBuilder {
        let mut b = PsdBuilder::new(4, 4).depth(depth);
        let px = if depth == 16 { PixelData::Rgba16((0..64).map(|i| i * 997).collect()) } else { PixelData::Rgba8((0..64).map(|i| i * 3).collect()) };
        b.push_layer(LayerSpec::new("a", 0, 0, 4, 4, px));
        b
    }

    /// Version 1 counts its layer section in 32 bits: with more layer data than that, a builder
    /// asked to go large writes a PSB. (The limit is lowered here: 4 GiB of layers is no test.)
    #[test]
    fn layer_data_over_the_version_1_section_is_written_as_a_psb() {
        for depth in [8, 16] {
            let len = layered(depth).build().unwrap().layer_info.unwrap().unpadded_len(Version::Psd).unwrap();
            for (limit, version) in [(len + 33, Version::Psd), (len + 32, Version::Psd), (len + 31, Version::Psb)] {
                let mut b = layered(depth).large_document_if_needed();
                b.section_limit = limit;
                let f = b.build().unwrap();
                assert_eq!(f.header.version, version, "depth {depth}, limit {limit}");
                let bytes = f.to_bytes().unwrap();
                assert_eq!(PsdFile::from_bytes(&bytes).unwrap(), f);
            }
            // Not asked: the version stays as set.
            let mut b = layered(depth);
            b.section_limit = 0;
            assert_eq!(b.build().unwrap().header.version, Version::Psd);
        }
    }

    #[test]
    fn a_side_over_30000_is_written_as_a_psb_when_asked() {
        let version = |b: PsdBuilder| b.large_document_if_needed().build().unwrap().header.version;
        assert_eq!(version(PsdBuilder::new(30_000, 1)), Version::Psd);
        assert_eq!(version(PsdBuilder::new(30_001, 1)), Version::Psb);
        assert_eq!(version(PsdBuilder::new(1, 30_001)), Version::Psb);
        let mut wide_layer = PsdBuilder::new(4, 4);
        wide_layer.push_layer(LayerSpec::new("w", 0, 0, 30_001, 1, PixelData::Rgba8(vec![0; 30_001 * 4])));
        assert_eq!(version(wide_layer), Version::Psb);
        let mut tall_mask = PsdBuilder::new(4, 4);
        let mut spec = LayerSpec::new("m", 0, 0, 1, 1, PixelData::Rgba8(vec![0; 4]));
        spec.mask = Some(MaskSpec { rect: Rect::from_xywh(0, 0, 1, 30_001), data: vec![0; 30_001], default_color: 0, disabled: false });
        tall_mask.push_layer(spec);
        assert_eq!(version(tall_mask), Version::Psb);
    }

    #[test]
    fn a_cancelled_build_stops_before_the_next_layer() {
        let mut b = layered(8);
        b.push_layer(LayerSpec::new("b", 0, 0, 1, 1, PixelData::Rgba8(vec![0; 4])));
        for stop_at in 0..4 {
            let asked = std::cell::Cell::new(0);
            let r = b.build_cancellable(&|| {
                asked.set(asked.get() + 1);
                asked.get() <= stop_at
            });
            assert_eq!(r.unwrap_err(), PsdError::Cancelled, "{stop_at}");
            assert_eq!(asked.get(), stop_at + 1, "nothing is asked after the refusal");
        }
        assert!(b.build_cancellable(&|| true).is_ok());
    }
}
