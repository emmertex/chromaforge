//! AVIF (AV1 Image File Format), read-only.
//!
//! The container is HEIF (ISO/IEC 23008-12) over ISO-BMFF; we read the boxes ourselves (`meta`,
//! `pitm`, `iloc`, `iinf`, `iref`, `iprp`/`ipco`/`ipma`, `idat`), and the AV1 still picture is
//! decoded by `filmcraft-av1`, a clean-room pure-Rust AV1 decoder (no `unsafe`). Supported: the
//! primary item as one `av01` image or a `grid` of them; 8-, 10- and 12-bit; 4:2:0, 4:2:2, 4:4:4
//! and monochrome; full or limited range; the `nclx` colour description (or the AV1 sequence
//! header's) and an ICC profile (`prof` / `rICC`); `clap`, `irot` and `imir` are applied (so the
//! reported orientation is 1, as for HEIC); EXIF and XMP items. PQ and HLG files decode to linear
//! light with SDR white (203 cd/m²) at 1.0, highlights above it kept, unless the file carries an ICC
//! profile: then the profile describes the samples and they go through it as they are. A hostile
//! file is an error, not an abort: extents, container counts, transform properties and grid tiles
//! are capped, a grid is held to a pixel budget and must cover its output, and the decode honours
//! `max_pixels` and `max_bytes`. A picture whose size differs from its item's `ispe` is resampled to
//! the `ispe` size, as libavif does (no `ispe` mismatch is refused; a grid's own `ispe` is not
//! consulted, its header gives the output size). Alpha (an auxiliary image)
//! is ignored: the colour image is shown as if over black, as Lightroom shows it. EXIF and XMP come
//! from `lcc_meta` (`crates/meta/src/heif.rs`), the reader import uses. Native only: on wasm32 a
//! panic aborts instead of unwinding, so the web build refuses AVIF rather than risk the decoder.
//!
//! Sources: ISO/IEC 23008-12 (HEIF) and the AV1 Image File Format specification v1.1.0 (box
//! layouts), ITU-T H.273 (colour code points), ITU-R BT.2100 (PQ / HLG); own design.

use crate::convert::{Buf, Meta, Model, Raw, finish};
use crate::{DecodeOptions, Decoded, Error, Format, Result};
use std::borrow::Cow;
use std::collections::HashMap;

const F: Format = Format::Avif;
/// Most boxes in one box list, items, properties and `iref` boxes we accept: far above real files,
/// bounds hostile ones. The boundary is strict: this many is read, one more is refused.
const MAX_ITEMS: usize = 1 << 16;
/// Most `iloc` extents over all items. Zero-width `iloc` fields make an extent cost no bytes, so
/// this is what bounds the extent lists a tiny file can ask for (item count alone does not).
const MAX_EXTENTS: usize = 1 << 16;
/// Most item-to-property associations over all items (an `ipma` entry lists up to 255).
const MAX_ASSOCIATIONS: usize = 1 << 18;

fn bad(m: impl Into<String>) -> Error {
    Error::Malformed(F, m.into())
}

/// A big-endian reader over a byte slice that never panics: every read past the end is an error.
/// Shared with the gain-map writer, which reads the base file it just encoded with it.
pub(crate) struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    pub(crate) fn new(b: &'a [u8]) -> Self {
        Rd { b, p: 0 }
    }
    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.p.checked_add(n).ok_or_else(|| bad("box overflows"))?;
        let s = self.b.get(self.p..end).ok_or_else(|| bad("box truncated"))?;
        self.p = end;
        Ok(s)
    }
    pub(crate) fn u8(&mut self) -> Result<u8> {
        self.take(1)?.first().copied().ok_or_else(|| bad("box truncated"))
    }
    pub(crate) fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().map_err(|_| bad("box truncated"))?))
    }
    pub(crate) fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().map_err(|_| bad("box truncated"))?))
    }
    /// An unsigned big-endian number of `n` (0, 1, 2, 4 or 8) bytes.
    pub(crate) fn uint(&mut self, n: usize) -> Result<u64> {
        if n > 8 {
            return Err(bad("field too wide"));
        }
        Ok(self.take(n)?.iter().fold(0u64, |a, &x| (a << 8) | u64::from(x)))
    }
    /// A NUL-terminated string (the terminator is consumed; an unterminated one runs to the end).
    pub(crate) fn cstr(&mut self) -> Result<&'a [u8]> {
        let rest = self.rest();
        let n = rest.iter().position(|&c| c == 0).unwrap_or(rest.len());
        let s = self.take(n)?;
        if self.p < self.b.len() {
            self.p += 1;
        }
        Ok(s)
    }
    pub(crate) fn rest(&self) -> &'a [u8] {
        self.b.get(self.p..).unwrap_or(&[])
    }
}

/// The child boxes of `b`: (type, payload).
pub(crate) fn boxes(b: &[u8]) -> Result<Vec<([u8; 4], &[u8])>> {
    let mut out = Vec::new();
    let mut p = 0usize;
    // a tail shorter than a box header is padding
    while let Some(rest) = b.get(p..).filter(|r| r.len() >= 8) {
        let mut r = Rd::new(rest);
        let size32 = r.u32()?;
        let ty: [u8; 4] = r.take(4)?.try_into().map_err(|_| bad("box truncated"))?;
        let (hdr, size) = match size32 {
            0 => (8usize, rest.len() as u64),
            1 => (16, r.uint(8)?),
            s => (8, u64::from(s)),
        };
        let size = usize::try_from(size).map_err(|_| bad("box too large"))?;
        if size < hdr || size > rest.len() {
            return Err(bad(format!("box {} has a bad size", String::from_utf8_lossy(&ty))));
        }
        out.push((ty, rest.get(hdr..size).unwrap_or(&[])));
        if out.len() > MAX_ITEMS {
            return Err(bad("too many boxes"));
        }
        p = p.checked_add(size).ok_or_else(|| bad("box overflows"))?;
    }
    Ok(out)
}

#[derive(Clone, Debug, Default)]
struct Extent {
    offset: u64,
    length: u64,
}

#[derive(Clone, Debug, Default)]
struct Loc {
    method: u8,
    /// `iloc` data reference index: 0 = this file.
    dref: u16,
    base: u64,
    extents: Vec<Extent>,
}

/// One `infe`. The item's name and (for `mime` items) content type are not read: EXIF and XMP
/// items are found by `lcc_meta`, which the decode uses for them.
#[derive(Clone, Copy, Debug)]
struct ItemInfo {
    id: u32,
    ty: [u8; 4],
    /// A non-zero protection index: the item's data is protected (encrypted or signed), not plain bytes.
    protected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Nclx {
    primaries: u16,
    transfer: u16,
    matrix: u16,
    full_range: bool,
}

/// A `clap` clean aperture as stored: width and height are unsigned (numerator, denominator),
/// the offsets of the aperture's centre from the image's are signed numerators over unsigned
/// denominators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Clap {
    w: (u32, u32),
    h: (u32, u32),
    dx: (i32, u32),
    dy: (i32, u32),
}

/// The most transform properties (`clap`/`irot`/`imir`) one item may carry. Real files have at
/// most one of each; every one costs a pass over the picture, so a list of hundreds is hostile.
/// The same cap as `lcc-heif`'s.
const MAX_TRANSFORMS: usize = 12;

#[derive(Clone, Copy, Debug)]
enum Transform {
    /// Clean aperture.
    Clap(Clap),
    /// Anticlockwise rotation by `n` × 90°.
    Rot(u8),
    /// Mirror, as HEIF amendment 2, libheif and libavif read it: 0 = top and bottom exchanged, 1 = left and right exchanged.
    Mir(u8),
}

#[derive(Clone, Debug)]
enum Prop {
    Av1c(Vec<u8>),
    Nclx(Nclx),
    Icc(Vec<u8>),
    Ispe(u32, u32),
    T(Transform),
    Other,
}

#[derive(Default)]
struct Container<'a> {
    file: &'a [u8],
    primary: u32,
    types: Vec<ItemInfo>,
    /// item id → index into `types` (the first description of an id wins)
    type_ix: HashMap<u32, usize>,
    locs: Vec<(u32, Loc)>,
    /// item id → index into `locs` (the first location of an id wins)
    loc_ix: HashMap<u32, usize>,
    extents: usize,
    idat: &'a [u8],
    props: Vec<Prop>,
    /// item → 1-based property indices, in file order over every `ipma` entry naming it.
    assoc: HashMap<u32, Vec<usize>>,
    assoc_entries: usize,
    assoc_total: usize,
    /// (type, from, to…)
    refs: Vec<([u8; 4], u32, Vec<u32>)>,
}

fn parse(file: &[u8]) -> Result<Container<'_>> {
    let top = boxes(file)?;
    let meta = top.iter().find(|(t, _)| t == b"meta").map(|(_, b)| *b).ok_or_else(|| {
        if top.iter().any(|(t, _)| t == b"moov") { Error::Unsupported(F, "an AVIF image sequence (animated AVIF)") } else { bad("no meta box") }
    })?;
    let mut c = Container { file, ..Default::default() };
    let meta = meta.get(4..).ok_or_else(|| bad("meta box truncated"))?;
    for (t, b) in boxes(meta)? {
        let mut r = Rd::new(b);
        match &t {
            b"pitm" => {
                let v = r.u8()?;
                r.take(3)?;
                c.primary = if v == 0 { u32::from(r.u16()?) } else { r.u32()? };
            }
            b"iloc" => parse_iloc(&mut r, &mut c)?,
            b"iinf" => {
                let v = r.u8()?;
                r.take(3)?;
                let _count = if v == 0 { u32::from(r.u16()?) } else { r.u32()? };
                for (t, b) in boxes(r.rest())? {
                    if &t != b"infe" {
                        continue;
                    }
                    let mut r = Rd::new(b);
                    let v = r.u8()?;
                    r.take(3)?;
                    if v < 2 {
                        continue;
                    }
                    let id = if v == 2 { u32::from(r.u16()?) } else { r.u32()? };
                    let protected = r.u16()? != 0;
                    let ty: [u8; 4] = r.take(4)?.try_into().map_err(|_| bad("box truncated"))?;
                    c.type_ix.entry(id).or_insert(c.types.len());
                    c.types.push(ItemInfo { id, ty, protected });
                    if c.types.len() > MAX_ITEMS {
                        return Err(bad("too many items"));
                    }
                }
            }
            b"iref" => {
                let v = r.u8()?;
                r.take(3)?;
                for (t, b) in boxes(r.rest())? {
                    let mut r = Rd::new(b);
                    let id = |r: &mut Rd| if v == 0 { r.u16().map(u32::from) } else { r.u32() };
                    let from = id(&mut r)?;
                    let n = r.u16()?;
                    let mut to = Vec::with_capacity(usize::from(n).min(64));
                    for _ in 0..n {
                        to.push(id(&mut r)?);
                    }
                    c.refs.push((t, from, to));
                    if c.refs.len() > MAX_ITEMS {
                        return Err(bad("too many references"));
                    }
                }
            }
            b"idat" => c.idat = b,
            b"iprp" => parse_iprp(b, &mut c)?,
            _ => {}
        }
    }
    if c.primary == 0 {
        return Err(bad("no primary item"));
    }
    Ok(c)
}

fn parse_iloc(r: &mut Rd, c: &mut Container) -> Result<()> {
    let v = r.u8()?;
    r.take(3)?;
    if v > 2 {
        return Err(Error::Unsupported(F, "iloc version"));
    }
    let a = r.u8()?;
    let b = r.u8()?;
    let (off_size, len_size, base_size) = (usize::from(a >> 4), usize::from(a & 15), usize::from(b >> 4));
    let index_size = if v >= 1 { usize::from(b & 15) } else { 0 };
    let count = if v < 2 { u32::from(r.u16()?) } else { r.u32()? };
    for _ in 0..count {
        let id = if v < 2 { u32::from(r.u16()?) } else { r.u32()? };
        let method = if v >= 1 { (r.u16()? & 15) as u8 } else { 0 };
        let dref = r.u16()?;
        let base = r.uint(base_size)?;
        let n = usize::from(r.u16()?);
        // zero-width fields make an extent cost no input bytes: count them before reading any
        c.extents = c.extents.saturating_add(n);
        if c.extents > MAX_EXTENTS {
            return Err(bad("too many item extents"));
        }
        let mut extents = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            r.uint(index_size)?;
            let offset = r.uint(off_size)?;
            let length = r.uint(len_size)?;
            extents.push(Extent { offset, length });
        }
        c.loc_ix.entry(id).or_insert(c.locs.len());
        c.locs.push((id, Loc { method, dref, base, extents }));
        if c.locs.len() > MAX_ITEMS {
            return Err(bad("too many items"));
        }
    }
    Ok(())
}

fn parse_iprp(b: &[u8], c: &mut Container) -> Result<()> {
    for (t, b) in boxes(b)? {
        match &t {
            b"ipco" => {
                for (t, b) in boxes(b)? {
                    c.props.push(parse_prop(&t, b)?);
                    if c.props.len() > MAX_ITEMS {
                        return Err(bad("too many properties"));
                    }
                }
            }
            b"ipma" => {
                let mut r = Rd::new(b);
                let v = r.u8()?;
                let flags = r.take(3)?;
                let wide = flags.get(2).is_some_and(|f| f & 1 != 0);
                let n = r.u32()?;
                for _ in 0..n {
                    let id = if v == 0 { u32::from(r.u16()?) } else { r.u32()? };
                    let k = r.u8()?;
                    c.assoc_entries += 1;
                    c.assoc_total = c.assoc_total.saturating_add(usize::from(k));
                    if c.assoc_entries > MAX_ITEMS || c.assoc_total > MAX_ASSOCIATIONS {
                        return Err(bad("too many associations"));
                    }
                    let list = c.assoc.entry(id).or_default();
                    for _ in 0..k {
                        let idx = if wide { usize::from(r.u16()? & 0x7fff) } else { usize::from(r.u8()? & 0x7f) };
                        list.push(idx);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_prop(t: &[u8; 4], b: &[u8]) -> Result<Prop> {
    let mut r = Rd::new(b);
    Ok(match t {
        b"av1C" => Prop::Av1c(b.get(4..).unwrap_or(&[]).to_vec()),
        b"colr" => {
            let kind = r.take(4)?;
            match kind {
                b"nclx" => Prop::Nclx(Nclx { primaries: r.u16()?, transfer: r.u16()?, matrix: r.u16()?, full_range: r.u8()? & 0x80 != 0 }),
                b"prof" | b"rICC" => Prop::Icc(r.rest().to_vec()),
                _ => Prop::Other,
            }
        }
        b"ispe" => {
            r.take(4)?;
            Prop::Ispe(r.u32()?, r.u32()?)
        }
        b"irot" => Prop::T(Transform::Rot(r.u8()? & 3)),
        b"imir" => Prop::T(Transform::Mir(r.u8()? & 1)),
        // A zero denominator is not refused here but when the crop is worked out ([`crop_rect`]), so
        // the header and the decode agree on it and an item nobody decodes cannot fail the file.
        b"clap" => {
            let (w, h) = ((r.u32()?, r.u32()?), (r.u32()?, r.u32()?));
            let (dx, dy) = ((r.u32()? as i32, r.u32()?), (r.u32()? as i32, r.u32()?));
            Prop::T(Transform::Clap(Clap { w, h, dx, dy }))
        }
        _ => Prop::Other,
    })
}

impl<'a> Container<'a> {
    fn item_type(&self, id: u32) -> Option<[u8; 4]> {
        self.info(id).map(|t| t.ty)
    }
    fn info(&self, id: u32) -> Option<&ItemInfo> {
        self.type_ix.get(&id).and_then(|&i| self.types.get(i))
    }
    fn props_of(&self, id: u32) -> impl Iterator<Item = &Prop> {
        self.assoc.get(&id).into_iter().flatten().filter_map(|&i| i.checked_sub(1).and_then(|i| self.props.get(i)))
    }
    /// Where item `id`'s bytes are: the data they sit in (the file, or `idat`) and one range of it
    /// per extent. The extents together may hold no more bytes than that data does: a length of 0
    /// means "to the end of the data", so zero-width or repeated extents would otherwise multiply
    /// the file by the extent count.
    fn ranges(&self, id: u32) -> Result<(&'a [u8], Vec<std::ops::Range<usize>>)> {
        if self.info(id).is_some_and(|t| t.protected) {
            return Err(Error::Unsupported(F, "a protected item"));
        }
        let loc = self.loc_ix.get(&id).and_then(|&i| self.locs.get(i)).map(|l| &l.1).ok_or_else(|| bad(format!("item {id} has no location")))?;
        if loc.dref != 0 {
            return Err(Error::Unsupported(F, "item data in another file"));
        }
        let src = match loc.method {
            0 => self.file,
            1 => self.idat,
            _ => return Err(Error::Unsupported(F, "item data by reference to another item")),
        };
        let mut total = 0usize;
        let mut out = Vec::with_capacity(loc.extents.len().min(64));
        for e in &loc.extents {
            let start = loc.base.checked_add(e.offset).ok_or_else(|| bad("item offset overflows"))?;
            let start = usize::try_from(start).map_err(|_| bad("item offset out of range"))?;
            let end = if e.length == 0 {
                src.len()
            } else {
                usize::try_from(e.length).ok().and_then(|l| start.checked_add(l)).ok_or_else(|| bad("item length overflows"))?
            };
            if src.get(start..end).is_none() {
                return Err(bad("item data runs past the end of the file"));
            }
            total = total.saturating_add(end - start);
            if total > src.len() {
                return Err(bad("the item's extents hold more bytes than the data they are in"));
            }
            out.push(start..end);
        }
        Ok((src, out))
    }
    /// The size of item `id`'s data, without reading it ([`Self::ranges`]' checks apply).
    fn data_len(&self, id: u32) -> Result<usize> {
        Ok(self.ranges(id)?.1.iter().map(|r| r.len()).sum())
    }
    /// Item `id`'s data: borrowed from the file when it is one extent, assembled otherwise.
    fn data(&self, id: u32) -> Result<Cow<'a, [u8]>> {
        let (src, ranges) = self.ranges(id)?;
        if let [one] = ranges.as_slice() {
            return src.get(one.clone()).map(Cow::Borrowed).ok_or_else(|| bad("item data runs past the end of the file"));
        }
        let total: usize = ranges.iter().map(|r| r.len()).sum();
        let mut out = Vec::new();
        out.try_reserve_exact(total).map_err(|_| Error::TooLarge(0, 0))?;
        for r in ranges {
            out.extend_from_slice(src.get(r).ok_or_else(|| bad("item data runs past the end of the file"))?);
        }
        Ok(Cow::Owned(out))
    }
    fn refs_from(&self, kind: &[u8; 4], from: u32) -> Vec<u32> {
        self.refs.iter().filter(|r| &r.0 == kind && r.1 == from).flat_map(|r| r.2.iter().copied()).collect()
    }
    fn ispe(&self, id: u32) -> Option<(u32, u32)> {
        self.props_of(id).find_map(|p| if let Prop::Ispe(w, h) = p { Some((*w, *h)) } else { None })
    }
    /// The item's transforms in order, at most [`MAX_TRANSFORMS`].
    fn transforms(&self, id: u32) -> Result<Vec<Transform>> {
        let mut out = Vec::new();
        for t in self.props_of(id).filter_map(|p| if let Prop::T(t) = p { Some(*t) } else { None }) {
            if out.len() >= MAX_TRANSFORMS {
                return Err(bad(format!("the image carries more than {MAX_TRANSFORMS} transform properties")));
            }
            out.push(t);
        }
        Ok(out)
    }
}

/// The rectangle `(left, top, width, height)` a `clap` selects from a `w` × `h` image. Its centre
/// is `((w - 1) / 2 + horizOff, (h - 1) / 2 + vertOff)`; a corner that falls between two pixels
/// is rounded as libheif does (measured against libheif 1.23, as `lcc-heif` pins): left down, top
/// up. An aperture that is empty, larger than the image or leaves it, or has a zero denominator,
/// is an error, as in `lcc-heif`.
fn crop_rect(w: usize, h: usize, c: Clap) -> Result<(usize, usize, usize, usize)> {
    let impossible = || bad("clap selects an impossible rectangle");
    let size = |(n, d): (u32, u32)| (d != 0).then(|| n / d).ok_or_else(impossible);
    let (cw, ch) = (size(c.w)? as usize, size(c.h)? as usize);
    if cw == 0 || ch == 0 || cw > w || ch > h {
        return Err(impossible());
    }
    // twice the corner, so the half pixels of odd sizes stay exact
    let twice = |full: usize, cropped: usize, (n, d): (i32, u32)| -> Result<i64> {
        if d == 0 {
            return Err(impossible());
        }
        Ok((full - cropped) as i64 + (2 * i64::from(n)).div_euclid(i64::from(d)))
    };
    let left = twice(w, cw, c.dx)?.div_euclid(2);
    let top = (twice(h, ch, c.dy)? + 1).div_euclid(2);
    let left = usize::try_from(left).map_err(|_| impossible())?;
    let top = usize::try_from(top).map_err(|_| impossible())?;
    if left.saturating_add(cw) > w || top.saturating_add(ch) > h {
        return Err(impossible());
    }
    Ok((left, top, cw, ch))
}

/// The size after `clap` / `irot`, from a stored size.
fn displayed(mut w: u32, mut h: u32, ts: &[Transform]) -> Result<(u32, u32)> {
    for t in ts {
        match *t {
            Transform::Clap(c) => {
                let (_, _, cw, ch) = crop_rect(w as usize, h as usize, c)?;
                // the aperture is no larger than the image, so these cannot fall back
                (w, h) = (u32::try_from(cw).unwrap_or(w), u32::try_from(ch).unwrap_or(h));
            }
            Transform::Rot(n) if n % 2 == 1 => std::mem::swap(&mut w, &mut h),
            _ => {}
        }
    }
    Ok((w, h))
}

/// The size of the primary item: its `ispe`, or a grid's output size. A grid's own `ispe` is not
/// consulted: libavif 1.4.2 decodes a grid at its header's size whatever the grid item's `ispe`
/// says (measured with an `ispe` smaller than, equal to and larger than a 128 × 128 header), so
/// the header and the decode read the one number.
fn primary_size(c: &Container) -> Result<(u32, u32)> {
    let id = c.primary;
    let ty = match c.item_type(id) {
        Some(t) if &t == b"av01" || &t == b"grid" => t,
        Some(_) => return Err(Error::Unsupported(F, "the primary item is not an AV1 image or a grid")),
        None => return Err(bad("the primary item is not described")),
    };
    let (w, h) = if &ty == b"grid" { grid_header(&c.data(id)?)?.2 } else { c.ispe(id).ok_or_else(|| bad("the primary item has no size (ispe)"))? };
    if w == 0 || h == 0 {
        return Err(bad("zero dimension"));
    }
    Ok((w, h))
}

/// Largest gain map we read (far above any real one; bounds hostile files).
const MAX_GAIN_MAP_PIXELS: u64 = 1 << 27;

/// The gain map of a gain-map AVIF (see `avif_gainmap`): the `tmap` item's payload and the gain
/// map item's 8-bit codes with its size. `None` when the primary item is not the first input of a
/// `tmap` item whose second input is an `av01` item, or when that item does not decode.
pub(crate) fn gain_map(bytes: &[u8]) -> Option<(Vec<u8>, usize, usize, Vec<u8>)> {
    let c = parse(bytes).ok()?;
    // as libavif reads it: the first `dimg` input of the `tmap` item is the base, the second the gain map
    let (tmap, gain_id) = c.types.iter().filter(|t| &t.ty == b"tmap").find_map(|t| {
        let inputs = c.refs_from(b"dimg", t.id);
        let [base, gain] = inputs.as_slice() else { return None };
        (*base == c.primary && c.item_type(*gain) == Some(*b"av01")).then_some((t.id, *gain))
    })?;
    // refuse by the declared size before decoding anything
    if c.ispe(gain_id).is_some_and(|(w, h)| u64::from(w) * u64::from(h) > MAX_GAIN_MAP_PIXELS) {
        return None;
    }
    let p = decode_item(&c, gain_id, &DecodeOptions::default()).ok()?;
    let (w, h) = (p.w, p.h);
    let luma = p.planes.first()?;
    if w == 0 || h == 0 || w as u64 * h as u64 > MAX_GAIN_MAP_PIXELS || luma.len() < w * h {
        return None;
    }
    // the item's own colour description (or the AV1 header's) says whether its samples are full or limited range
    let full_range = c.props_of(gain_id).find_map(|q| if let Prop::Nclx(n) = q { Some(n.full_range) } else { None }).unwrap_or(p.nclx.full_range);
    let codes = luma.get(..w * h)?.iter().map(|&v| gain_code(v, p.bits, full_range)).collect();
    Some((c.data(tmap).ok()?.into_owned(), w, h, codes))
}

/// A gain map luma sample of `bits` bits brought to an 8-bit code: 0..max for full range, the
/// 16..235 (scaled up for more bits) of limited range stretched to 0..255.
fn gain_code(v: u16, bits: u8, full_range: bool) -> u8 {
    let bits = bits.clamp(8, 16);
    let max = ((1u32 << bits) - 1) as f32;
    let (lo, span) = if full_range {
        (0.0, max)
    } else {
        let scale = f32::from(1u16 << (bits - 8));
        (16.0 * scale, 219.0 * scale)
    };
    ((f32::from(v) - lo) / span * 255.0).round().clamp(0.0, 255.0) as u8
}

/// The displayed size (container transforms applied, so orientation 1), from the boxes alone.
pub(crate) fn header(bytes: &[u8]) -> Result<(u32, u32, u16)> {
    let c = parse(bytes)?;
    let (w, h) = primary_size(&c)?;
    let (w, h) = displayed(w, h, &c.transforms(c.primary)?)?;
    Ok((w, h, 1))
}

/// (rows, columns, output size) of a `grid` item.
fn grid_header(d: &[u8]) -> Result<(u32, u32, (u32, u32))> {
    let mut r = Rd::new(d);
    if r.u8()? != 0 {
        return Err(Error::Unsupported(F, "a grid version"));
    }
    let flags = r.u8()?;
    let rows = u32::from(r.u8()?) + 1;
    let cols = u32::from(r.u8()?) + 1;
    let n = if flags & 1 != 0 { 4 } else { 2 };
    let (w, h) = (r.uint(n)?, r.uint(n)?);
    let (Ok(w), Ok(h)) = (u32::try_from(w), u32::try_from(h)) else { return Err(bad("grid output too large")) };
    Ok((rows, cols, (w, h)))
}

/// One decoded AV1 picture with the colour facts we need.
struct Pic {
    w: usize,
    h: usize,
    bits: u8,
    ssx: usize,
    ssy: usize,
    mono: bool,
    planes: [Vec<u16>; 3],
    nclx: Nclx,
}

fn decode_av1(c: &Container, id: u32) -> Result<Pic> {
    let data = c.data(id)?;
    let mut dec = filmcraft_av1::Decoder::new();
    let e = |e: filmcraft_av1::Error| match e {
        filmcraft_av1::Error::Unsupported(w) => Error::Unsupported(F, w),
        other => bad(format!("AV1: {other}")),
    };
    // The sequence header normally travels in the item too; the av1C copy covers files where it doesn't.
    let config = c.props_of(id).find_map(|p| if let Prop::Av1c(o) = p { Some(o.as_slice()) } else { None });
    let mut pics = Vec::new();
    if let Some(cfg) = config.filter(|o| !o.is_empty()) {
        pics.extend(dec.decode(cfg).map_err(e)?);
    }
    pics.extend(dec.decode(&data).map_err(e)?);
    pics.extend(dec.flush_result().map_err(e)?);
    let p = pics.into_iter().next().ok_or_else(|| bad("the AV1 data holds no picture"))?;
    let (w, h) = (p.width as usize, p.height as usize);
    let (ssx, ssy) = (usize::from(p.subsampling_x.min(1)), usize::from(p.subsampling_y.min(1)));
    let need = w.checked_mul(h).ok_or_else(|| bad("picture too large"))?;
    let cneed = ((w + ssx) >> ssx).checked_mul((h + ssy) >> ssy).ok_or_else(|| bad("picture too large"))?;
    if need == 0 || p.planes[0].len() < need || (!p.mono_chrome && (p.planes[1].len() < cneed || p.planes[2].len() < cneed)) {
        return Err(bad("AV1 picture planes are short"));
    }
    let nclx = Nclx {
        primaries: u16::from(p.color_primaries),
        transfer: u16::from(p.transfer_characteristics),
        matrix: u16::from(p.matrix_coefficients),
        full_range: p.full_range,
    };
    Ok(Pic { w, h, bits: p.bit_depth.clamp(8, 16), ssx, ssy, mono: p.mono_chrome, planes: p.planes, nclx })
}

/// How the three coded channels map to R, G, B (H.273 `MatrixCoefficients`).
///
/// The same table as `lcc-heif`'s `ycc.rs` (that crate keeps it private, so it is repeated here):
/// unknown, reserved and unspecified codes are BT.601, as libheif and the AVIF readers have it, 10
/// (BT.2020 constant luminance) is approximated by its non-constant matrix, and 11 to 14 (SMPTE
/// 2085, chromaticity-derived, ICtCp) are not modelled, so they read as BT.601 too.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Matrix {
    /// 0: the channels are G, B, R.
    Identity,
    /// 8: YCgCo.
    YCgCo,
    /// Every Kr/Kb matrix: R = Y + `cr_r`·Cr, G = Y − `cb_g`·Cb − `cr_g`·Cr, B = Y + `cb_b`·Cb.
    Kr { cr_r: f32, cb_g: f32, cr_g: f32, cb_b: f32 },
}

impl Matrix {
    fn from_code(code: u16) -> Matrix {
        let (kr, kb) = match code {
            0 => return Matrix::Identity,
            8 => return Matrix::YCgCo,
            1 => (0.2126, 0.0722),
            4 => (0.30, 0.11),
            7 => (0.212, 0.087),
            9 | 10 => (0.2627, 0.0593),
            // 5, 6 (BT.601), 2 (unspecified) and the rest
            _ => (0.299, 0.114),
        };
        let kg = 1.0 - kr - kb;
        Matrix::Kr { cr_r: 2.0 * (1.0 - kr), cb_g: 2.0 * kb * (1.0 - kb) / kg, cr_g: 2.0 * kr * (1.0 - kr) / kg, cb_b: 2.0 * (1.0 - kb) }
    }
}

/// A sample type a picture is converted to: `f32` keeps what is outside 0..1 (HDR), `u16` is the
/// 16-bit result an ordinary picture needs, converted in one pass.
trait Sample: Copy + Default + Send + Sync {
    fn from_unit(v: f32) -> Self;
}

impl Sample for f32 {
    fn from_unit(v: f32) -> f32 {
        v
    }
}

impl Sample for u16 {
    fn from_unit(v: f32) -> u16 {
        (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16
    }
}

/// For each luma position along one axis of a picture of `len` samples, the two chroma sites it
/// mixes and the weight of the second: bilinear between chroma sites centred on their luma pairs.
fn chroma_axis(len: usize, ss: usize, n: usize) -> Vec<(usize, usize, f32)> {
    let last = n.saturating_sub(1);
    (0..len)
        .map(|v| {
            if ss == 0 {
                return (v.min(last), v.min(last), 0.0);
            }
            let f = ((v as f32 + 0.5) / 2.0 - 0.5).max(0.0);
            let i = f as usize;
            (i.min(last), (i + 1).min(last), f - i as f32)
        })
        .collect()
}

/// YCbCr → non-linear R'G'B' 0..1 (`f32` may slightly exceed it), interleaved. Reads the sample
/// range as the file says: full, or limited (16..235 luma, 16..240 chroma at 8 bits, scaled up for
/// more); an identity matrix (GBR) scales all three planes like luma. A monochrome picture is grey
/// whatever the matrix. The result is allocated fallibly and converted a row at a time in parallel.
fn to_rgb<T: Sample>(p: &Pic, nclx: Nclx) -> Result<Vec<T>> {
    let max = ((1u32 << p.bits) - 1) as f32;
    let scale = f32::from(1u16 << (p.bits - 8).min(8));
    // Normalised Y = (v − y_off)·y_mul, Cb/Cr = (v − mid)·c_mul.
    let (y_off, y_mul, c_mul) =
        if nclx.full_range { (0.0, 1.0 / max, 1.0 / max) } else { (16.0 * scale, 1.0 / (219.0 * scale), 1.0 / (224.0 * scale)) };
    let mid = f32::from(1u16 << (p.bits - 1).min(15));
    let (cw, ch) = ((p.w + p.ssx) >> p.ssx, (p.h + p.ssy) >> p.ssy);
    let matrix = Matrix::from_code(nclx.matrix);
    let mut out = crate::convert::try_filled(crate::checked_samples(p.w, p.h, 3)?, T::default(), (p.w, p.h))?;
    let (xs, ys) = (chroma_axis(p.w, p.ssx, cw), chroma_axis(p.h, p.ssy, ch));
    let site = |plane: &[u16], x: usize, y: usize| f32::from(plane.get(y * cw + x).copied().unwrap_or(0));
    let luma_plane = p.planes.first().map_or(&[][..], Vec::as_slice);
    lcc_raster::par_rows(&mut out, p.w * 3, |y, row| {
        let Some(&(y0, y1, fy)) = ys.get(y) else { return };
        for (x, px) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let yv = f32::from(luma_plane.get(y * p.w + x).copied().unwrap_or(0));
            let rgb = if p.mono {
                let v = (yv - y_off) * y_mul;
                [v, v, v]
            } else {
                let Some(&(x0, x1, fx)) = xs.get(x) else { return };
                let chroma = |plane: &[u16]| {
                    let top = site(plane, x0, y0) * (1.0 - fx) + site(plane, x1, y0) * fx;
                    let bot = site(plane, x0, y1) * (1.0 - fx) + site(plane, x1, y1) * fx;
                    top * (1.0 - fy) + bot * fy
                };
                let (u, v) = (chroma(&p.planes[1]), chroma(&p.planes[2]));
                match matrix {
                    // G, B, R all read like luma
                    Matrix::Identity => [(v - y_off) * y_mul, (yv - y_off) * y_mul, (u - y_off) * y_mul],
                    Matrix::YCgCo => {
                        let (yn, cg, co) = ((yv - y_off) * y_mul, (u - mid) * c_mul, (v - mid) * c_mul);
                        let t = yn - cg;
                        [t + co, yn + cg, t - co]
                    }
                    Matrix::Kr { cr_r, cb_g, cr_g, cb_b } => {
                        let (yn, u, v) = ((yv - y_off) * y_mul, (u - mid) * c_mul, (v - mid) * c_mul);
                        [yn + cr_r * v, yn - cb_g * u - cr_g * v, yn + cb_b * u]
                    }
                }
            };
            for (o, c) in px.iter_mut().zip(rgb) {
                *o = T::from_unit(c);
            }
        }
    });
    Ok(out)
}

/// A `nw` × `nh` interleaved 3-channel image whose pixel (x, y) is the source's pixel `src(x, y)`.
fn remap<T: Copy + Default + Send + Sync>(
    v: &[T],
    w: usize,
    (nw, nh): (usize, usize),
    src: impl Fn(usize, usize) -> (usize, usize) + Sync + Send,
) -> Result<Vec<T>> {
    let mut o = crate::convert::try_filled(crate::checked_samples(nw, nh, 3)?, T::default(), (nw, nh))?;
    lcc_raster::par_rows(&mut o, nw * 3, |y, row| {
        for (x, px) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let (sx, sy) = src(x, y);
            let at = (sy * w + sx) * 3;
            if let Some(s) = v.get(at..at + 3) {
                px.copy_from_slice(s);
            }
        }
    });
    Ok(o)
}

/// Apply the container's transforms in order to an interleaved 3-channel image. A quarter-turn
/// rotation is one pass, whatever its count, and a mirror works in place; a crop and a rotation
/// allocate the result fallibly. An impossible `clap` is an error ([`crop_rect`]).
fn apply_transforms<T: Copy + Default + Send + Sync>(mut v: Vec<T>, mut w: usize, mut h: usize, ts: &[Transform]) -> Result<(Vec<T>, usize, usize)> {
    for t in ts {
        match *t {
            Transform::Clap(c) => {
                let (x0, y0, nw, nh) = crop_rect(w, h, c)?;
                let mut o = Vec::new();
                o.try_reserve_exact(crate::checked_samples(nw, nh, 3)?).map_err(|_| Error::TooLarge(nw as u64, nh as u64))?;
                for row in v.chunks_exact(w * 3).skip(y0).take(nh) {
                    o.extend_from_slice(row.get(x0 * 3..(x0 + nw) * 3).ok_or_else(|| bad("clap selects an impossible rectangle"))?);
                }
                (v, w, h) = (o, nw, nh);
            }
            Transform::Rot(n) => {
                // anticlockwise: n = 1 sends (x, y) to (y, w-1-x) and the size to h × w
                let (r, size) = match n & 3 {
                    1 => (remap(&v, w, (h, w), |x, y| (w - 1 - y, x))?, (h, w)),
                    2 => (remap(&v, w, (w, h), |x, y| (w - 1 - x, h - 1 - y))?, (w, h)),
                    3 => (remap(&v, w, (h, w), |x, y| (y, h - 1 - x))?, (h, w)),
                    _ => continue,
                };
                (v, (w, h)) = (r, size);
            }
            Transform::Mir(0) => {
                // top and bottom exchanged
                let row = w * 3;
                for y in 0..h / 2 {
                    let (top, bottom) = v.split_at_mut((h - 1 - y) * row);
                    if let (Some(a), Some(b)) = (top.get_mut(y * row..(y + 1) * row), bottom.get_mut(..row)) {
                        a.swap_with_slice(b);
                    }
                }
            }
            Transform::Mir(_) => {
                // left and right exchanged
                for row in v.chunks_exact_mut(w * 3) {
                    row.as_chunks_mut::<3>().0.reverse();
                }
            }
        }
    }
    Ok((v, w, h))
}

/// What resampling a picture to another size holds a pixel of the new size: the planes it ends
/// as ([`PLANE_BYTES_PER_PIXEL`]) and the `f32` copy of each plane and its intermediate pass.
const SCALE_BYTES_PER_PIXEL: u64 = PLANE_BYTES_PER_PIXEL + 24;

/// One plane of `pw` × `ph` samples resampled to `nw` × `nh`, kept to the sample range of `bits`.
fn scale_plane(src: &[u16], (pw, ph): (usize, usize), (nw, nh): (usize, usize), bits: u8) -> Result<Vec<u16>> {
    let too_large = || Error::TooLarge(nw as u64, nh as u64);
    let mut data: Vec<f32> = Vec::new();
    data.try_reserve_exact(src.len()).map_err(|_| too_large())?;
    data.extend(src.iter().map(|&v| f32::from(v)));
    let img = lcc_raster::Image { width: pw, height: ph, data };
    let img = lcc_raster::resample::try_resize(&img, nw, nh, lcc_raster::resample::Filter::Bilinear).map_err(|_| too_large())?;
    let max = f32::from(u16::MAX >> (16 - u32::from(bits.clamp(1, 16))));
    let mut out: Vec<u16> = Vec::new();
    out.try_reserve_exact(img.data.len()).map_err(|_| too_large())?;
    out.extend(img.data.iter().map(|&v| v.round().clamp(0.0, max) as u16));
    Ok(out)
}

/// A picture resampled to `w` × `h` (its chroma planes to the matching subsampled size).
fn scale_pic(p: Pic, w: u32, h: u32, opts: &DecodeOptions) -> Result<Pic> {
    // by the target size, before anything of it is allocated
    crate::convert::check_budget(F, u64::from(w), u64::from(h), SCALE_BYTES_PER_PIXEL, opts)?;
    let (nw, nh) = (w as usize, h as usize);
    let chroma = |w: usize, h: usize| (((w + p.ssx) >> p.ssx).max(1), ((h + p.ssy) >> p.ssy).max(1));
    let planes = if p.mono {
        [scale_plane(&p.planes[0], (p.w, p.h), (nw, nh), p.bits)?, Vec::new(), Vec::new()]
    } else {
        let (from, to) = (chroma(p.w, p.h), chroma(nw, nh));
        [
            scale_plane(&p.planes[0], (p.w, p.h), (nw, nh), p.bits)?,
            scale_plane(&p.planes[1], from, to, p.bits)?,
            scale_plane(&p.planes[2], from, to, p.bits)?,
        ]
    };
    Ok(Pic { w: nw, h: nh, planes, ..p })
}

/// Decode one image item at the size its `ispe` declares. An AV1 picture is not padded, so when
/// its size differs from the `ispe` it is resampled to it. libavif 1.4.2 does the same, for the
/// primary item and for the tiles of a grid, larger or smaller than the picture alike; it refuses
/// only an `ispe` of zero. (Measured by patching the `ispe` of files `avifenc` wrote: `avifdec`
/// decodes a 33 × 17 picture as 32 × 16, 34 × 17, 40 × 20 and 1 × 1.)
fn decode_item(c: &Container, id: u32, opts: &DecodeOptions) -> Result<Pic> {
    let p = decode_av1(c, id)?;
    match c.ispe(id) {
        Some((w, h)) if (u64::from(w), u64::from(h)) != (p.w as u64, p.h as u64) => scale_pic(p, w, h, opts),
        _ => Ok(p),
    }
}

/// The least a decode of a picture of the declared size holds: RGB at 16 bits.
const MIN_BYTES_PER_PIXEL: u64 = 6;
/// The most an AV1 picture's three planes hold per pixel (4:4:4 at 16 bits a sample).
const PLANE_BYTES_PER_PIXEL: u64 = 6;
/// The most tiles a grid may have. Real grids have tens to a few hundred.
const MAX_GRID_TILES: usize = 1 << 12;
/// How many times `max_pixels` the distinct tiles of a grid may hold together: tiles cover the
/// canvas rounded up to whole tiles, so legitimate grids sit near 1. As in the HEIF decoder.
const GRID_BUDGET: u64 = 2;

/// A grid item's layout.
struct Grid {
    cols: usize,
    gw: usize,
    gh: usize,
    /// The tile items, row by row.
    tiles: Vec<u32>,
}

fn grid_layout(c: &Container) -> Result<Grid> {
    let (rows, cols, (gw, gh)) = grid_header(&c.data(c.primary)?)?;
    let tiles = c.refs_from(b"dimg", c.primary);
    if tiles.is_empty() || tiles.len() as u64 != u64::from(rows) * u64::from(cols) {
        return Err(bad("grid tile count doesn't match its rows and columns"));
    }
    if tiles.len() > MAX_GRID_TILES {
        return Err(bad(format!("the grid has {} tiles, over the {MAX_GRID_TILES}-tile limit", tiles.len())));
    }
    if tiles.iter().any(|&t| c.item_type(t) != Some(*b"av01")) {
        return Err(bad("a grid tile is not an AV1 image"));
    }
    Ok(Grid { cols: cols as usize, gw: gw as usize, gh: gh as usize, tiles })
}

/// Check a decoded picture against the options: `max_pixels`, and its planes plus one converted
/// picture of `T` against `max_bytes`.
fn check_picture<T: Sample>(p: &Pic, opts: &DecodeOptions) -> Result<()> {
    crate::convert::check_budget(F, p.w as u64, p.h as u64, PLANE_BYTES_PER_PIXEL + 3 * std::mem::size_of::<T>() as u64, opts)
}

/// The converted pixels, transforms applied, and the bit depth of the source: one picture, or a
/// grid whose `first` tile has been decoded.
fn pixels<T: Sample>(
    c: &Container,
    grid: Option<&Grid>,
    first: Pic,
    nclx: Nclx,
    ts: &[Transform],
    opts: &DecodeOptions,
) -> Result<(Vec<T>, usize, usize, u8)> {
    let bits = first.bits;
    let (rgb, w, h) = match grid {
        None => {
            check_picture::<T>(&first, opts)?;
            let rgb = to_rgb::<T>(&first, nclx)?;
            (rgb, first.w, first.h)
        }
        Some(g) => grid_canvas::<T>(c, g, first, nclx, opts)?,
    };
    let (rgb, w, h) = apply_transforms(rgb, w, h, ts)?;
    Ok((rgb, w, h, bits))
}

/// Compose a grid. Each distinct tile is decoded once (a grid may list one tile at every
/// cell), tiles wholly outside the canvas are not decoded, the tiles must cover the canvas, and
/// the distinct tiles together hold at most [`GRID_BUDGET`] times `max_pixels` and no more item
/// data than the file has bytes.
fn grid_canvas<T: Sample>(c: &Container, g: &Grid, first: Pic, nclx: Nclx, opts: &DecodeOptions) -> Result<(Vec<T>, usize, usize)> {
    let (tw, th, bits) = (first.w, first.h, first.bits);
    check_picture::<T>(&first, opts)?;
    let (gw, gh) = (g.gw, g.gh);
    if g.cols.saturating_mul(tw) < gw || (g.tiles.len() / g.cols).saturating_mul(th) < gh {
        return Err(bad("the grid's tiles do not cover its output size"));
    }
    // the visible cells of each distinct tile, in order of first appearance
    let mut order: Vec<u32> = Vec::new();
    let mut cells: HashMap<u32, Vec<(usize, usize)>> = HashMap::new();
    for (i, &t) in g.tiles.iter().enumerate() {
        let (ox, oy) = ((i % g.cols) * tw, (i / g.cols) * th);
        if ox >= gw || oy >= gh {
            continue;
        }
        let at = cells.entry(t).or_default();
        if at.is_empty() {
            order.push(t);
        }
        at.push((ox, oy));
    }
    let work = (order.len() as u64).saturating_mul(tw as u64 * th as u64);
    if work > opts.max_pixels.saturating_mul(GRID_BUDGET) {
        return Err(bad(format!("the grid's tiles hold {work} pixels, over the {}-pixel limit", opts.max_pixels.saturating_mul(GRID_BUDGET))));
    }
    let mut item_bytes = 0usize;
    for &t in &order {
        item_bytes = item_bytes.saturating_add(c.data_len(t)?);
        if item_bytes > c.file.len() {
            return Err(bad("the grid's tiles hold more item data than the file has bytes"));
        }
    }
    crate::convert::check_budget(F, gw as u64, gh as u64, 3 * std::mem::size_of::<T>() as u64, opts)?;
    let mut out = crate::convert::try_filled(crate::checked_samples(gw, gh, 3)?, T::default(), (gw, gh))?;
    let mut first = Some(first);
    for &t in &order {
        let p = match first.take() {
            Some(p) => p,
            None => {
                let p = decode_item(c, t, opts)?;
                if (p.w, p.h, p.bits) != (tw, th, bits) {
                    return Err(bad("grid tiles differ in size or bit depth"));
                }
                p
            }
        };
        let tile = to_rgb::<T>(&p, nclx)?;
        drop(p);
        for &(ox, oy) in cells.get(&t).map_or(&[][..], Vec::as_slice) {
            let n = tw.min(gw - ox);
            for y in 0..th.min(gh - oy) {
                let (d, s) = (((oy + y) * gw + ox) * 3, y * tw * 3);
                let dst = out.get_mut(d..d + n * 3);
                let src = tile.get(s..s + n * 3);
                let (Some(dst), Some(src)) = (dst, src) else { return Err(bad("a grid tile falls outside the canvas")) };
                dst.copy_from_slice(src);
            }
        }
    }
    Ok((out, gw, gh))
}

/// PQ / HLG samples (non-linear, in place) to linear light with SDR white at 1.0, kept above it.
fn to_linear(rgb: &mut [f32], width: usize, transfer: u16) {
    if transfer == 16 {
        lcc_raster::par_rows(rgb, width * 3, |_, row| {
            for e in row {
                *e = crate::encode::pq_decode(*e) / crate::encode::HDR_REFERENCE_WHITE_NITS;
            }
        });
    } else {
        let k = lcc_color::LUMA_2020;
        lcc_raster::par_rows(rgb, width * 3, |_, row| {
            for c3 in row.as_chunks_mut::<3>().0 {
                // inverse OETF, then the OOTF (system gamma 1.2 on luminance), display light / SDR white
                let s = (*c3).map(|e| lcc_color::transfer::hlg_decode(f64::from(e.clamp(0.0, 1.0))) as f32);
                let ys = k[0] * s[0] + k[1] * s[1] + k[2] * s[2];
                let g = if ys > 0.0 { ys.powf(0.2) } else { 0.0 };
                let f = crate::encode::HLG_REFERENCE_PEAK_NITS / crate::encode::HDR_REFERENCE_WHITE_NITS;
                *c3 = s.map(|e| e * g * f);
            }
        });
    }
}

pub(crate) fn decode(bytes: &[u8], opts: &DecodeOptions) -> Result<Decoded> {
    let c = parse(bytes)?;
    let (sw, sh) = primary_size(&c)?;
    let id = c.primary;
    let ts = c.transforms(id)?;
    displayed(sw, sh, &ts)?; // an impossible clap is refused before anything is decoded
    // by the declared size, before any picture is decoded or buffer allocated
    crate::convert::check_budget(F, u64::from(sw), u64::from(sh), MIN_BYTES_PER_PIXEL, opts)?;
    let file_nclx = c.props_of(id).find_map(|p| if let Prop::Nclx(n) = p { Some(*n) } else { None });
    let icc = c.props_of(id).find_map(|p| if let Prop::Icc(b) = p { Some(b.clone()) } else { None });
    let grid = if c.item_type(id) == Some(*b"grid") { Some(grid_layout(&c)?) } else { None };
    // the picture, or the grid's first tile, tells the colour description when the file has none
    let first = decode_item(&c, grid.as_ref().and_then(|g| g.tiles.first().copied()).unwrap_or(id), opts)?;
    let nclx = file_nclx.unwrap_or(first.nclx);
    // PQ and HLG decode to linear light; with an ICC profile the profile describes the samples
    // and the colour management reads them through it, so they stay as they are.
    let hdr = icc.is_none() && matches!(nclx.transfer, 16 | 18);

    // EXIF and XMP: the same reader the catalogue uses (`lcc_meta`'s HEIF items, iPhone prefixes and
    // grid tiles included). It is more lenient than the box walk above about a damaged tail, so a
    // file that imports can still be refused here.
    let lcc_meta::Embedded { exif, xmp, .. } = lcc_meta::embedded(bytes);

    let (buf, meta, w, h, bits) = if hdr {
        let (mut rgb, w, h, bits) = pixels::<f32>(&c, grid.as_ref(), first, nclx, &ts, opts)?;
        to_linear(&mut rgb, w, nclx.transfer);
        let space = crate::space::SourceSpace::from_cicp(nclx.primaries, 8)
            .or_else(|| crate::space::SourceSpace::from_cicp(9, 8))
            .ok_or_else(|| bad("no linear colour space"))?;
        (Buf::F32(rgb), Meta { exif, xmp, orientation: Some(1), already_linear: Some(space), ..Default::default() }, w, h, bits)
    } else {
        let (rgb, w, h, bits) = pixels::<u16>(&c, grid.as_ref(), first, nclx, &ts, opts)?;
        let hint = crate::space::SourceSpace::from_cicp(nclx.primaries, nclx.transfer);
        (Buf::U16(rgb), Meta { icc, exif, xmp, orientation: Some(1), hint, ..Default::default() }, w, h, bits)
    };
    // the picture has been brought to the size the file declared ([`decode_item`], [`primary_size`]),
    // so the buffer's size is the source size
    let source =
        (u32::try_from(w).map_err(|_| Error::TooLarge(w as u64, h as u64))?, u32::try_from(h).map_err(|_| Error::TooLarge(w as u64, h as u64))?);
    let raw = Raw { width: w, height: h, model: Model::Rgb, alpha: false, premultiplied: false, buf, bit_depth: bits };
    finish(F, raw, meta, source, opts)
}

// The helpers below are not `#[test]` functions and the cfg is not a bare `test`, so clippy's
// allow-in-tests settings do not reach them.
#[cfg(all(test, feature = "avif", not(target_arch = "wasm32")))]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::{EncodeImage, EncodeMeta, HdrTransfer, Samples, encode_avif, encode_avif_hdr};

    /// A smooth sRGB test card with a saturated band, 8-bit RGB.
    fn card(w: usize, h: usize) -> Vec<u8> {
        (0..w * h).flat_map(|i| [(i % w * 255 / (w - 1)) as u8, (i / w * 255 / (h - 1)) as u8, if i % w < w / 4 { 230 } else { 40 }]).collect()
    }

    fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
        a.iter().zip(b).map(|(&x, &y)| (f64::from(x) - f64::from(y)).abs()).sum::<f64>() / a.len() as f64
    }

    fn rgb8(d: &Decoded) -> Vec<u8> {
        d.to_srgb8().data.iter().flat_map(|p| [p[0], p[1], p[2]]).collect()
    }

    #[test]
    fn eight_bit_round_trip_with_exif() {
        let (w, h) = (48usize, 32usize);
        let px = card(w, h);
        let exif: &[u8] = b"II*\0\x08\0\0\0\0\0\0\0";
        let meta = EncodeMeta { exif: Some(exif), ..Default::default() };
        let file = encode_avif(&EncodeImage::new(w as u32, h as u32, 3, Samples::U8(&px)), 95, 8, &meta).unwrap();
        assert_eq!(crate::read_header(&file).unwrap().width, w as u32);
        let d = crate::decode(&file, crate::DecodeOptions::default()).unwrap();
        assert_eq!((d.width, d.height, d.orientation, d.format), (w as u32, h as u32, 1, Format::Avif));
        assert_eq!(d.exif.as_deref(), Some(exif));
        let diff = mean_abs_diff(&px, &rgb8(&d));
        assert!(diff < 4.0, "mean difference {diff}");
    }

    #[test]
    fn ten_bit_round_trip() {
        let (w, h) = (40usize, 24usize);
        let px: Vec<u16> = card(w, h).iter().map(|&v| u16::from(v) * 257).collect();
        let file = encode_avif(&EncodeImage::new(w as u32, h as u32, 3, Samples::U16(&px)), 95, 8, &EncodeMeta::default()).unwrap();
        let d = crate::decode(&file, crate::DecodeOptions::default()).unwrap();
        assert_eq!(d.bit_depth, 10);
        let diff = mean_abs_diff(&card(w, h), &rgb8(&d));
        assert!(diff < 4.0, "mean difference {diff}");
    }

    #[test]
    fn hdr_round_trips_keep_highlights_above_white() {
        let (w, h) = (32usize, 16usize);
        // linear Rec. 2020: left half grey 0.18, right half 4 × SDR white
        let rgb: Vec<f32> = (0..w * h).flat_map(|i| if i % w < w / 2 { [0.18f32; 3] } else { [4.0; 3] }).collect();
        for t in [HdrTransfer::Pq, HdrTransfer::Hlg] {
            let file = encode_avif_hdr(w as u32, h as u32, &rgb, 98, 8, &EncodeMeta::default(), t).unwrap();
            let d = crate::decode(&file, crate::DecodeOptions::default()).unwrap();
            let lin = d.to_working();
            let at = |x: usize| lin.data[8 * w + x][1];
            assert!((at(4) / 0.18 - 1.0).abs() < 0.08, "{t:?}: grey {}", at(4));
            assert!((at(w - 4) / 4.0 - 1.0).abs() < 0.08, "{t:?}: highlight {}", at(w - 4));
        }
    }

    #[test]
    fn downscaled_and_size_limited_decodes() {
        let px = card(64, 64);
        let file = encode_avif(&EncodeImage::new(64, 64, 3, Samples::U8(&px)), 80, 10, &EncodeMeta::default()).unwrap();
        let d = crate::decode(&file, crate::DecodeOptions::fit(16, 16)).unwrap();
        assert_eq!((d.width, d.height, d.source_width), (16, 16, 64));
        let small = crate::DecodeOptions { max_pixels: 100, ..Default::default() };
        assert!(matches!(crate::decode(&file, small), Err(Error::TooLarge(64, 64))));
    }

    #[test]
    fn transforms_rotate_mirror_and_crop() {
        // 3 × 2 image, pixel value = index
        let v: Vec<f32> = (0..6).flat_map(|i| [i as f32; 3]).collect();
        let g = |v: &[f32]| v.chunks(3).map(|c| c[0] as u8).collect::<Vec<_>>();
        let run = |ts: &[Transform]| {
            let (r, w, h) = apply_transforms(v.clone(), 3, 2, ts).unwrap();
            (w, h, g(&r))
        };
        // anticlockwise: the right column becomes the top row
        assert_eq!(run(&[Transform::Rot(1)]), (2, 3, vec![2, 5, 1, 4, 0, 3]));
        assert_eq!(run(&[Transform::Rot(2)]), (3, 2, vec![5, 4, 3, 2, 1, 0]));
        assert_eq!(run(&[Transform::Rot(3)]), (2, 3, vec![3, 0, 4, 1, 5, 2]));
        assert_eq!(run(&[Transform::Rot(0)]), (3, 2, vec![0, 1, 2, 3, 4, 5]));
        // axis 0 exchanges top and bottom, axis 1 left and right (libheif's and libavif's reading)
        assert_eq!(run(&[Transform::Mir(0)]), (3, 2, vec![3, 4, 5, 0, 1, 2]));
        assert_eq!(run(&[Transform::Mir(1)]), (3, 2, vec![2, 1, 0, 5, 4, 3]));
        // a mirror over an odd number of rows leaves the middle row where it is
        let (m, ..) = apply_transforms((0..9).flat_map(|i| [i as f32; 3]).collect(), 3, 3, &[Transform::Mir(0)]).unwrap();
        assert_eq!(g(&m), vec![6, 7, 8, 3, 4, 5, 0, 1, 2]);
        assert_eq!(displayed(3, 2, &[Transform::Rot(3)]).unwrap(), (2, 3));
    }

    fn clap(w: u32, h: u32, ho: i32, vo: i32) -> Clap {
        Clap { w: (w, 1), h: (h, 1), dx: (ho, 1), dy: (vo, 1) }
    }

    #[test]
    fn clap_corners_round_like_libheif() {
        // The same values `lcc-heif` pins, measured against libheif 1.23 on a 512 × 512 picture.
        assert_eq!(crop_rect(512, 512, clap(301, 201, 0, 0)).unwrap(), (105, 156, 301, 201));
        assert_eq!(crop_rect(512, 512, clap(300, 200, 0, 0)).unwrap(), (106, 156, 300, 200));
        assert_eq!(crop_rect(512, 512, clap(301, 201, 37, -21)).unwrap(), (142, 135, 301, 201));
        assert_eq!(crop_rect(512, 512, clap(301, 201, -3, 5)).unwrap(), (102, 161, 301, 201));
        assert_eq!(crop_rect(512, 512, clap(300, 201, 0, 0)).unwrap(), (106, 156, 300, 201));
        assert_eq!(crop_rect(1500, 1000, clap(1001, 701, 37, -21)).unwrap(), (286, 129, 1001, 701));
        // a fractional aperture size is cut down, as libheif does: 601/2 = 300
        let half = Clap { w: (601, 2), ..clap(300, 200, 0, 0) };
        assert_eq!(crop_rect(512, 512, half).unwrap(), (106, 156, 300, 200));
        // 3 × 2, a 1 × 1 aperture one pixel right of centre: the half-pixel top rounds up a row
        let v: Vec<f32> = (0..6).flat_map(|i| [i as f32; 3]).collect();
        let (c, w, h) = apply_transforms(v.clone(), 3, 2, &[Transform::Clap(clap(1, 1, 1, 0))]).unwrap();
        assert_eq!((w, h, c[0] as u8), (1, 1, 5));
        let (c, ..) = apply_transforms(v, 3, 2, &[Transform::Clap(clap(2, 1, 1, 0))]).unwrap();
        assert_eq!(c.chunks(3).map(|p| p[0] as u8).collect::<Vec<_>>(), vec![4, 5]);
        assert_eq!(displayed(512, 512, &[Transform::Clap(clap(301, 201, 0, 0)), Transform::Rot(1)]).unwrap(), (201, 301));
    }

    #[test]
    fn impossible_claps_are_errors() {
        for c in [
            clap(0, 1, 0, 0),
            clap(4, 1, 0, 0),
            clap(3, 2, 1, 0),
            clap(3, 2, 0, -1),
            Clap { w: (1, 0), ..clap(1, 1, 0, 0) },
            Clap { dx: (0, 0), ..clap(1, 1, 0, 0) },
            // a numerator of 2^31 or more is a large unsigned size, not a negative one
            Clap { w: (u32::MAX, 1), ..clap(1, 1, 0, 0) },
        ] {
            assert!(crop_rect(3, 2, c).is_err(), "{c:?}");
            assert!(apply_transforms(vec![0f32; 18], 3, 2, &[Transform::Clap(c)]).is_err(), "{c:?}");
            assert!(displayed(3, 2, &[Transform::Clap(c)]).is_err(), "{c:?}");
        }
        // the whole image, and a corner of it, are fine: the cap is at the image, not below it
        assert_eq!(crop_rect(3, 2, clap(3, 2, 0, 0)).unwrap(), (0, 0, 3, 2));
        assert_eq!(crop_rect(3, 2, clap(1, 1, 1, 0)).unwrap(), (2, 1, 1, 1));
        assert_eq!(crop_rect(3, 2, clap(1, 1, -1, 0)).unwrap(), (0, 1, 1, 1));
    }

    #[test]
    fn hostile_files_are_errors_not_panics() {
        let px = card(16, 16);
        let file = encode_avif(&EncodeImage::new(16, 16, 3, Samples::U8(&px)), 60, 10, &EncodeMeta::default()).unwrap();
        // every truncation: the box parser never panics, and a decode is an error or an image
        for n in 0..file.len() {
            let _ = header(&file[..n]);
            let _ = crate::decode_unguarded(&file[..n], Format::Avif, &crate::DecodeOptions::default());
        }
        // byte flips through the container and the AV1 data
        for i in (0..file.len()).step_by(3) {
            for x in [0x01u8, 0x80, 0xff] {
                let mut m = file.clone();
                m[i] ^= x;
                let _ = header(&m);
                // the unguarded decode, so a panic in our own code is not turned into an error by the guard
                let _ = crate::decode_unguarded(&m, Format::Avif, &crate::DecodeOptions::default());
            }
        }
        // box sizes that point far outside the file
        let mut b = b"\0\0\0\x14ftypavif\0\0\0\0avif".to_vec();
        b.extend_from_slice(b"\xff\xff\xff\xffmeta\0\0\0\0");
        assert!(crate::decode(&b, crate::DecodeOptions::default()).is_err());
        let mut b = b"\0\0\0\x14ftypavif\0\0\0\0avif".to_vec();
        b.extend_from_slice(b"\0\0\0\x01meta\xff\xff\xff\xff\xff\xff\xff\xff");
        assert!(header(&b).is_err());
    }

    // ---- colour conversion ------------------------------------------------------------------------

    fn nclx(matrix: u16, full_range: bool) -> Nclx {
        Nclx { primaries: 1, transfer: 13, matrix, full_range }
    }

    /// A 4:4:4 picture, one pixel per entry of the three planes.
    fn pic444(bits: u8, y: &[u16], cb: &[u16], cr: &[u16]) -> Pic {
        Pic { w: y.len(), h: 1, bits, ssx: 0, ssy: 0, mono: false, planes: [y.to_vec(), cb.to_vec(), cr.to_vec()], nclx: nclx(1, true) }
    }

    fn close(got: &[f32], want: &[f32], tol: f32) {
        assert_eq!(got.len(), want.len(), "{got:?} vs {want:?}");
        for (g, w) in got.iter().zip(want) {
            assert!((g - w).abs() <= tol, "{got:?} vs {want:?}");
        }
    }

    #[test]
    fn limited_range_ends_map_to_black_and_white_at_every_depth() {
        // 8 bit: luma 16..235, chroma 128 is neutral; 10 bit: 64..940, 512; 12 bit: 256..3760, 2048
        for (bits, lo, hi, mid) in [(8u8, 16u16, 235u16, 128u16), (10, 64, 940, 512), (12, 256, 3760, 2048)] {
            let half = (lo + hi) / 2;
            let p = pic444(bits, &[lo, half, hi], &[mid; 3], &[mid; 3]);
            let m = f32::from(half - lo) / f32::from(hi - lo);
            let want = [0.0, 0.0, 0.0, m, m, m, 1.0, 1.0, 1.0];
            close(&to_rgb::<f32>(&p, nclx(1, false)).unwrap(), &want, 1e-6);
            // the same samples read as full range are not black and white
            let full = to_rgb::<f32>(&p, nclx(1, true)).unwrap();
            assert!(full[0] > 0.05 && full[6] < 0.95, "{bits}-bit full range {full:?}");
        }
        // 16-bit-input scaling (bits = 16 is `scale` 256)
        let p = pic444(16, &[4096, 60160], &[32768; 2], &[32768; 2]);
        close(&to_rgb::<f32>(&p, nclx(1, false)).unwrap(), &[0.0, 0.0, 0.0, 1.0, 1.0, 1.0], 1e-6);
    }

    /// (matrix code, Kr, Kb) as H.273 (and BT.601 for the codes it leaves out), written out here
    /// separately from the decoder's table.
    const MATRICES: &[(u16, f32, f32)] = &[
        (1, 0.2126, 0.0722),
        (2, 0.299, 0.114),
        (3, 0.299, 0.114),
        (4, 0.30, 0.11),
        (5, 0.299, 0.114),
        (6, 0.299, 0.114),
        (7, 0.212, 0.087),
        (9, 0.2627, 0.0593),
        (10, 0.2627, 0.0593),
        (11, 0.299, 0.114),
        (14, 0.299, 0.114),
        (15, 0.299, 0.114),
        (99, 0.299, 0.114),
        (u16::MAX, 0.299, 0.114),
    ];

    #[test]
    fn every_matrix_code_inverts_its_own_forward_conversion() {
        let colours: [[f32; 3]; 8] =
            [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 1.0, 1.0], [0.0, 0.0, 0.0], [0.2, 0.5, 0.9], [0.9, 0.1, 0.4], [0.5, 0.5, 0.5]];
        for &(code, kr, kb) in MATRICES {
            for full in [true, false] {
                // 12-bit codes from the forward conversion with these coefficients
                let (mut yy, mut cb, mut cr) = (vec![], vec![], vec![]);
                for [r, g, b] in colours {
                    let kg = 1.0 - kr - kb;
                    let y = kr * r + kg * g + kb * b;
                    let (u, v) = ((b - y) / (2.0 * (1.0 - kb)), (r - y) / (2.0 * (1.0 - kr)));
                    let (yc, cc) = if full { (y * 4095.0, 2048.0 + u * 4095.0) } else { (256.0 + y * 3504.0, 2048.0 + u * 3584.0) };
                    let cr_c = if full { 2048.0 + v * 4095.0 } else { 2048.0 + v * 3584.0 };
                    yy.push(yc.round().clamp(0.0, 4095.0) as u16);
                    cb.push(cc.round().clamp(0.0, 4095.0) as u16);
                    cr.push(cr_c.round().clamp(0.0, 4095.0) as u16);
                }
                let got = to_rgb::<f32>(&pic444(12, &yy, &cb, &cr), nclx(code, full)).unwrap();
                let want: Vec<f32> = colours.iter().flatten().copied().collect();
                close(&got, &want, 4e-3);
            }
        }
    }

    #[test]
    fn identity_matrix_reads_all_three_planes_like_luma() {
        // planes are G, B, R; limited range at 10 bits is 64..940 for every one of them
        let p = pic444(10, &[940, 64], &[64, 940], &[502, 502]);
        close(&to_rgb::<f32>(&p, nclx(0, false)).unwrap(), &[0.5, 1.0, 0.0, 0.5, 0.0, 1.0], 1e-6);
        // full range: the codes over the maximum
        let p = pic444(8, &[255, 0], &[0, 255], &[51, 51]);
        close(&to_rgb::<f32>(&p, nclx(0, true)).unwrap(), &[0.2, 1.0, 0.0, 0.2, 0.0, 1.0], 1e-6);
    }

    #[test]
    fn a_monochrome_picture_is_grey_under_every_matrix() {
        for code in [0u16, 1, 6, 8, 9] {
            let p = Pic { w: 2, h: 1, bits: 8, ssx: 1, ssy: 1, mono: true, planes: [vec![0, 255], vec![], vec![]], nclx: nclx(code, true) };
            close(&to_rgb::<f32>(&p, nclx(code, true)).unwrap(), &[0.0, 0.0, 0.0, 1.0, 1.0, 1.0], 1e-6);
        }
    }

    #[test]
    fn ycgco_is_decoded_not_read_as_bt601() {
        // full range: Y = 255 with neutral Cg and Co is white; Cg = +51/255 moves green up and red/blue down
        let p = pic444(8, &[255, 128], &[128, 179], &[128, 128]);
        close(&to_rgb::<f32>(&p, nclx(8, true)).unwrap(), &[1.0, 1.0, 1.0, 0.30196, 0.70196, 0.30196], 1e-4);
        // Co alone moves red up and blue down
        let p = pic444(8, &[128], &[128], &[179]);
        close(&to_rgb::<f32>(&p, nclx(8, true)).unwrap(), &[0.70196, 0.50196, 0.30196], 1e-4);
        // limited range: 16 is black, 235 white, chroma 128 neutral
        let p = pic444(8, &[16, 235], &[128; 2], &[128; 2]);
        close(&to_rgb::<f32>(&p, nclx(8, false)).unwrap(), &[0.0; 3].iter().chain(&[1.0; 3]).copied().collect::<Vec<_>>(), 1e-6);
    }

    #[test]
    fn subsampled_chroma_stays_flat_up_to_the_edges() {
        // 3 × 3 at 4:2:0 (2 × 2 chroma samples): a constant blue chroma gives one blue everywhere
        let p = Pic { w: 3, h: 3, bits: 8, ssx: 1, ssy: 1, mono: false, planes: [vec![128; 9], vec![200; 4], vec![128; 4]], nclx: nclx(1, true) };
        let rgb = to_rgb::<f32>(&p, nclx(1, true)).unwrap();
        for px in rgb.chunks(3) {
            close(px, &rgb[..3], 1e-6);
        }
        assert!(rgb[2] > rgb[0]);
    }

    #[test]
    fn the_16_bit_conversion_clamps_and_rounds() {
        assert_eq!([-1.0f32, 0.0, 0.5, 1.0, 2.0, f32::NAN].map(u16::from_unit), [0, 0, 32768, 65535, 65535, 0]);
        assert_eq!(f32::from_unit(2.5), 2.5);
    }

    // ---- hand-built containers -----------------------------------------------------------------

    fn bx(ty: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut v = (u32::try_from(payload.len() + 8).unwrap()).to_be_bytes().to_vec();
        v.extend_from_slice(ty);
        v.extend_from_slice(payload);
        v
    }

    /// ftyp + meta over `children` (the meta box's version and flags are added).
    fn meta_file(children: &[Vec<u8>]) -> Vec<u8> {
        let mut m = vec![0, 0, 0, 0];
        for c in children {
            m.extend_from_slice(c);
        }
        let mut f = bx(b"ftyp", b"avif\0\0\0\0avif");
        f.extend(bx(b"meta", &m));
        f
    }

    fn pitm(id: u16) -> Vec<u8> {
        bx(b"pitm", &[&[0u8; 4][..], &id.to_be_bytes()].concat())
    }

    /// An `iloc` (version 0, 4-byte offsets and lengths) of (id, data reference index, extents).
    fn iloc4(items: &[(u16, u16, &[(u32, u32)])]) -> Vec<u8> {
        let mut p = vec![0, 0, 0, 0, 0x44, 0];
        p.extend_from_slice(&u16::try_from(items.len()).unwrap().to_be_bytes());
        for (id, dref, ex) in items {
            p.extend_from_slice(&[&id.to_be_bytes()[..], &dref.to_be_bytes(), &u16::try_from(ex.len()).unwrap().to_be_bytes()].concat());
            for (o, l) in *ex {
                p.extend_from_slice(&o.to_be_bytes());
                p.extend_from_slice(&l.to_be_bytes());
            }
        }
        bx(b"iloc", &p)
    }

    /// An `iloc` whose offset, length and base fields are all zero bytes wide, so every extent
    /// costs no input at all: (id, extent count) per item.
    fn iloc0(items: &[(u16, u16)]) -> Vec<u8> {
        let mut p = vec![0, 0, 0, 0, 0, 0];
        p.extend_from_slice(&u16::try_from(items.len()).unwrap().to_be_bytes());
        for (id, n) in items {
            p.extend_from_slice(&[&id.to_be_bytes()[..], &[0, 0], &n.to_be_bytes()].concat());
        }
        bx(b"iloc", &p)
    }

    fn malformed(r: Result<impl std::fmt::Debug>, what: &str) {
        match r {
            Err(Error::Malformed(Format::Avif, m)) => assert!(m.contains(what), "{m:?} does not mention {what:?}"),
            other => {
                let shown = format!("{other:?}");
                panic!("expected a malformed-file error mentioning {what:?}, got {}", shown.chars().take(200).collect::<String>())
            }
        }
    }

    #[test]
    fn extents_are_capped_over_all_items_at_the_limit() {
        // zero-width extents: 65 535 + 1 = MAX_EXTENTS is read, one more is refused
        let ok = meta_file(&[pitm(1), iloc0(&[(1, 65535), (2, 1)])]);
        let c = parse(&ok).unwrap();
        assert_eq!(c.extents, MAX_EXTENTS);
        let over = meta_file(&[pitm(1), iloc0(&[(1, 65535), (2, 2)])]);
        malformed(parse(&over).map(|_| ()), "extents");
        // two items of the maximum count: far over, and refused before either list is read
        let over = meta_file(&[pitm(1), iloc0(&[(1, 65535), (2, 65535)])]);
        malformed(parse(&over).map(|_| ()), "extents");
    }

    #[test]
    fn item_data_may_not_exceed_the_data_it_sits_in() {
        let one = |ex: &[(u32, u32)]| meta_file(&[pitm(1), iloc4(&[(1, 0, ex)])]);
        // the file's size depends only on how many extents the item has
        let size = |k: usize| one(&vec![(0, 0); k]).len() as u32;
        let len = |f: &[u8]| parse(f).unwrap().data(1).map(|d| d.len());
        // extent length 0 reads to the end of the file: once is the file, twice is refused
        let f = one(&[(0, 0)]);
        assert_eq!(len(&f).unwrap(), f.len());
        malformed(len(&one(&[(0, 0), (0, 0)])), "more bytes");
        // zero-length extents from the last byte on take one byte each, still bounded by the file
        assert_eq!(len(&one(&[(size(8) - 1, 0); 8])).unwrap(), 8);
        // extents that cover the file exactly are fine, one byte more is not
        let n = size(2);
        assert_eq!(len(&one(&[(0, n - 40), (n - 40, 40)])).unwrap(), n as usize);
        malformed(len(&one(&[(0, n), (0, 1)])), "more bytes");
        // an extent that starts or ends past the file
        let n = size(1);
        malformed(len(&one(&[(n, 1)])), "past the end");
        malformed(len(&one(&[(n - 1, 2)])), "past the end");
    }

    #[test]
    fn data_in_another_file_or_protected_is_unsupported() {
        let f = meta_file(&[pitm(1), iloc4(&[(1, 1, &[(0, 4)])])]);
        assert!(matches!(parse(&f).unwrap().data(1), Err(Error::Unsupported(Format::Avif, _))));
        let infe = |prot: u8| bx(b"infe", &[&[2u8, 0, 0, 0, 0, 1, 0, prot][..], b"av01", &[0]].concat());
        let iinf = |prot| bx(b"iinf", &[&[0u8, 0, 0, 0, 0, 1][..], &infe(prot)].concat());
        let f = meta_file(&[pitm(1), iloc4(&[(1, 0, &[(0, 4)])]), iinf(0)]);
        assert_eq!(parse(&f).unwrap().data(1).unwrap().len(), 4);
        let f = meta_file(&[pitm(1), iloc4(&[(1, 0, &[(0, 4)])]), iinf(1)]);
        assert!(matches!(parse(&f).unwrap().data(1), Err(Error::Unsupported(Format::Avif, _))));
    }

    #[test]
    fn box_counts_are_capped_at_the_limit() {
        let empty = bx(b"free", b"");
        let n = |k: usize| empty.repeat(k);
        assert_eq!(boxes(&n(MAX_ITEMS)).unwrap().len(), MAX_ITEMS);
        malformed(boxes(&n(MAX_ITEMS + 1)).map(|_| ()), "too many boxes");
    }

    #[test]
    fn items_properties_and_associations_are_capped_at_the_limit() {
        let infe = |id: u32| bx(b"infe", &[&[2u8, 0, 0, 0][..], &(id as u16).to_be_bytes(), &[0, 0], b"av01", &[0]].concat());
        let iinf = |k: usize| bx(b"iinf", &[&[0u8; 6][..], &(0..k).flat_map(|i| infe(i as u32)).collect::<Vec<_>>()].concat());
        let half = MAX_ITEMS / 2;
        parse(&meta_file(&[pitm(1), iinf(half), iinf(half)])).unwrap();
        malformed(parse(&meta_file(&[pitm(1), iinf(half), iinf(half + 1)])).map(|_| ()), "too many items");
        // locations: version 2 counts items in 32 bits, zero-width fields
        let iloc2 = |k: u32| {
            let mut p = vec![2u8, 0, 0, 0, 0, 0];
            p.extend_from_slice(&k.to_be_bytes());
            for i in 0..k {
                // id, method, data reference index, extent count
                p.extend_from_slice(&[&i.to_be_bytes()[..], &[0, 0, 0, 0, 0, 0]].concat());
            }
            bx(b"iloc", &p)
        };
        parse(&meta_file(&[pitm(1), iloc2(MAX_ITEMS as u32)])).unwrap();
        malformed(parse(&meta_file(&[pitm(1), iloc2(MAX_ITEMS as u32 + 1)])).map(|_| ()), "too many items");
        // properties, over two `ipco` boxes
        let ipco = |k: usize| bx(b"ipco", &bx(b"free", b"").repeat(k));
        let iprp = |a: usize, b: usize| bx(b"iprp", &[ipco(a), ipco(b)].concat());
        parse(&meta_file(&[pitm(1), iprp(half, half)])).unwrap();
        malformed(parse(&meta_file(&[pitm(1), iprp(half, half + 1)])).map(|_| ()), "too many properties");
        // `ipma` entries (3 bytes each: id, no associations) and association counts (255 per entry)
        let ipma = |entries: &[u8]| {
            let mut p = vec![0u8, 0, 0, 0];
            p.extend_from_slice(&(entries.len() as u32).to_be_bytes());
            for (i, &k) in entries.iter().enumerate() {
                p.extend_from_slice(&(i as u16).to_be_bytes());
                p.push(k);
                p.extend(std::iter::repeat_n(0u8, usize::from(k)));
            }
            bx(b"iprp", &bx(b"ipma", &p))
        };
        parse(&meta_file(&[pitm(1), ipma(&vec![0; MAX_ITEMS])])).unwrap();
        malformed(parse(&meta_file(&[pitm(1), ipma(&vec![0; MAX_ITEMS + 1])])).map(|_| ()), "too many associations");
        let mut ks = vec![255u8; MAX_ASSOCIATIONS / 255];
        ks.push(u8::try_from(MAX_ASSOCIATIONS % 255).unwrap());
        parse(&meta_file(&[pitm(1), ipma(&ks)])).unwrap();
        *ks.last_mut().unwrap() += 1;
        malformed(parse(&meta_file(&[pitm(1), ipma(&ks)])).map(|_| ()), "too many associations");
    }

    #[test]
    fn box_sizes_at_and_around_the_header() {
        let with = |size: u32, rest: &[u8]| [&size.to_be_bytes()[..], b"free", rest].concat();
        // exactly the header: an empty payload is valid
        assert_eq!(boxes(&with(8, b"")).unwrap()[0].1, b"");
        // below the header
        for s in 2..8 {
            malformed(boxes(&with(s, b"abcd")).map(|_| ()), "bad size");
        }
        // exactly the rest of the data, and one more than it
        assert_eq!(boxes(&with(12, b"abcd")).unwrap()[0].1, b"abcd");
        malformed(boxes(&with(13, b"abcd")).map(|_| ()), "bad size");
        // size 0 runs to the end
        assert_eq!(boxes(&with(0, b"abcdefgh")).unwrap()[0].1, b"abcdefgh");
        // size 1: a 64-bit size follows; 16 is an empty box, 15 is below its header
        let big = |n: u64, rest: &[u8]| [&1u32.to_be_bytes()[..], b"free", &n.to_be_bytes(), rest].concat();
        assert_eq!(boxes(&big(16, b"")).unwrap()[0].1, b"");
        malformed(boxes(&big(15, b"")).map(|_| ()), "bad size");
        malformed(boxes(&big(17, b"")).map(|_| ()), "bad size");
        // a tail shorter than a header is padding
        assert_eq!(boxes(&[with(8, b""), vec![0; 7]].concat()).unwrap().len(), 1);
    }

    // ---- containers around real AV1 data ---------------------------------------------------------

    /// What the encoder wrote for a small picture: its AV1 data and the property boxes it travels with.
    struct Donor {
        data: Vec<u8>,
        /// The primary item's properties, whole boxes (`av1C`, `ispe`, `colr`, …).
        props: Vec<Vec<u8>>,
    }

    fn donor(w: usize, h: usize) -> Donor {
        let px = card(w, h);
        let file = encode_avif(&EncodeImage::new(w as u32, h as u32, 3, Samples::U8(&px)), 80, 10, &EncodeMeta::default()).unwrap();
        let c = parse(&file).unwrap();
        let data = c.data(c.primary).unwrap().into_owned();
        let top = boxes(&file).unwrap();
        let meta = top.iter().find(|(t, _)| t == b"meta").unwrap().1;
        let iprp = boxes(&meta[4..]).unwrap().into_iter().find(|(t, _)| t == b"iprp").unwrap().1;
        let ipco = boxes(iprp).unwrap().into_iter().find(|(t, _)| t == b"ipco").unwrap().1;
        let all: Vec<Vec<u8>> = boxes(ipco).unwrap().iter().map(|(t, b)| bx(t, b)).collect();
        let props = c.assoc[&c.primary].iter().map(|&i| all[i - 1].clone()).collect();
        Donor { data, props }
    }

    struct ItemSpec {
        id: u16,
        ty: [u8; 4],
        data: Vec<u8>,
        /// 1-based indices into the property list
        props: Vec<u8>,
        /// Share the bytes of the item at this position of the list instead of having any of its own.
        reuse: Option<usize>,
    }

    fn item(id: u16, ty: &[u8; 4], data: &[u8], props: &[u8]) -> ItemSpec {
        ItemSpec { id, ty: *ty, data: data.to_vec(), props: props.to_vec(), reuse: None }
    }

    /// A whole file: `items` (each one extent in `mdat`), the property boxes, and `iref` entries
    /// (type, from, to…).
    fn container(primary: u16, items: &[ItemSpec], props: &[Vec<u8>], refs: &[([u8; 4], u16, Vec<u16>)]) -> Vec<u8> {
        let infe = |i: &ItemSpec| bx(b"infe", &[&[2u8, 0, 0, 0][..], &i.id.to_be_bytes(), &[0, 0], &i.ty, &[0]].concat());
        let iinf =
            bx(b"iinf", &[&[0u8, 0, 0, 0][..], &(items.len() as u16).to_be_bytes(), &items.iter().flat_map(infe).collect::<Vec<_>>()].concat());
        let iref = bx(
            b"iref",
            &[
                &[0u8; 4][..],
                &refs
                    .iter()
                    .flat_map(|(t, from, to)| {
                        bx(
                            t,
                            &[
                                &from.to_be_bytes()[..],
                                &(to.len() as u16).to_be_bytes(),
                                &to.iter().flat_map(|x| x.to_be_bytes()).collect::<Vec<_>>(),
                            ]
                            .concat(),
                        )
                    })
                    .collect::<Vec<_>>(),
            ]
            .concat(),
        );
        let ipma = bx(
            b"ipma",
            &[
                &[0u8; 4][..],
                &(items.len() as u32).to_be_bytes(),
                &items.iter().flat_map(|i| [&i.id.to_be_bytes()[..], &[i.props.len() as u8], &i.props].concat()).collect::<Vec<_>>(),
            ]
            .concat(),
        );
        let iprp = bx(b"iprp", &[bx(b"ipco", &props.concat()), ipma].concat());
        let ftyp = bx(b"ftyp", b"avif\0\0\0\0avif");
        let len_of = |i: &ItemSpec| i.reuse.and_then(|j| items.get(j)).map_or(i.data.len(), |j| j.data.len()) as u32;
        let meta = |offsets: &[u32]| {
            let ex: Vec<[(u32, u32); 1]> = items.iter().zip(offsets).map(|(i, &o)| [(o, len_of(i))]).collect();
            let locs: Vec<(u16, u16, &[(u32, u32)])> = items.iter().zip(&ex).map(|(i, e)| (i.id, 0u16, &e[..])).collect();
            let kids = [pitm(primary), iinf.clone(), iloc4(&locs), iref.clone(), iprp.clone()].concat();
            bx(b"meta", &[&[0u8; 4][..], &kids].concat())
        };
        // every iloc field has a fixed width, so the size of meta does not depend on the offsets
        let mut at = (ftyp.len() + meta(&vec![0; items.len()]).len() + 8) as u32;
        let mut offsets: Vec<u32> = Vec::new();
        for i in items {
            offsets.push(match i.reuse.and_then(|j| offsets.get(j)) {
                Some(&o) => o,
                None => {
                    let o = at;
                    at += i.data.len() as u32;
                    o
                }
            });
        }
        [ftyp, meta(&offsets), bx(b"mdat", &items.iter().flat_map(|i| i.data.clone()).collect::<Vec<_>>())].concat()
    }

    fn irot(n: u8) -> Vec<u8> {
        bx(b"irot", &[n])
    }
    fn clap_box(c: Clap) -> Vec<u8> {
        let words = [c.w.0, c.w.1, c.h.0, c.h.1, c.dx.0 as u32, c.dx.1, c.dy.0 as u32, c.dy.1];
        bx(b"clap", &words.iter().flat_map(|x| x.to_be_bytes()).collect::<Vec<_>>())
    }

    /// One AV1 item with the donor's properties and `extra` ones after them.
    fn single(d: &Donor, extra: &[Vec<u8>]) -> Vec<u8> {
        let props: Vec<Vec<u8>> = d.props.iter().chain(extra).cloned().collect();
        let ix: Vec<u8> = (1..=props.len() as u8).collect();
        container(1, &[item(1, b"av01", &d.data, &ix)], &props, &[])
    }

    fn opts() -> DecodeOptions {
        DecodeOptions::default()
    }

    #[test]
    fn a_donor_container_decodes_like_the_encoder_file() {
        // the hand-built container the later tests vary: no transform, the donor's own size
        let d = donor(32, 16);
        let f = single(&d, &[]);
        assert_eq!(header(&f).unwrap(), (32, 16, 1));
        let img = crate::decode(&f, opts()).unwrap();
        assert_eq!((img.width, img.height, img.source_width, img.source_height), (32, 16, 32, 16));
    }

    #[test]
    fn transform_properties_are_capped_at_the_limit() {
        let d = donor(32, 16);
        // MAX_TRANSFORMS identity rotations are read, one more is refused, by the header and the decode alike
        let f = single(&d, &vec![irot(0); MAX_TRANSFORMS]);
        assert_eq!(header(&f).unwrap().0, 32);
        assert_eq!(crate::decode(&f, opts()).unwrap().width, 32);
        let f = single(&d, &vec![irot(0); MAX_TRANSFORMS + 1]);
        malformed(header(&f), "transform properties");
        malformed(crate::decode(&f, opts()), "transform properties");
        // a thousand of them through repeated associations and a thousand-entry list
        let f = single(&d, &vec![irot(0); 1000]);
        malformed(crate::decode(&f, opts()), "transform properties");
    }

    #[test]
    fn the_header_and_the_decode_agree_on_a_cropped_and_turned_image() {
        let d = donor(32, 16);
        // a 21 × 9 aperture, then a quarter turn: 9 × 21
        let f = single(&d, &[clap_box(clap(21, 9, 0, 0)), irot(1)]);
        assert_eq!(header(&f).unwrap(), (9, 21, 1));
        let img = crate::decode(&f, opts()).unwrap();
        assert_eq!((img.width, img.height, img.source_width, img.source_height, img.orientation), (9, 21, 9, 21, 1));
        // the crop takes the pixels libheif's rounding picks: left (32 - 21) / 2 rounded down = 5, top (16 - 9 + 1) / 2 = 4
        let whole = crate::decode(&single(&d, &[]), opts()).unwrap();
        let cropped = crate::decode(&single(&d, &[clap_box(clap(21, 9, 0, 0))]), opts()).unwrap();
        assert_eq!(cropped.image.data[0], whole.image.data[4 * 32 + 5]);
        // an impossible aperture is an error in both, a zero denominator included
        for bad_clap in [clap(40, 9, 0, 0), Clap { w: (21, 0), ..clap(21, 9, 0, 0) }] {
            let f = single(&d, &[clap_box(bad_clap)]);
            malformed(header(&f), "impossible rectangle");
            malformed(crate::decode(&f, opts()), "impossible rectangle");
        }
    }

    fn ispe_box(w: u32, h: u32) -> Vec<u8> {
        bx(b"ispe", &[&[0u8; 4][..], &w.to_be_bytes(), &h.to_be_bytes()].concat())
    }

    /// A `grid` payload: version 0, 16-bit output size.
    fn grid_payload(rows: usize, cols: usize, gw: u16, gh: u16) -> Vec<u8> {
        [&[0u8, 0, (rows - 1) as u8, (cols - 1) as u8][..], &gw.to_be_bytes(), &gh.to_be_bytes()].concat()
    }

    /// A grid of the donor's picture: `cells` names the tile item of each cell, row by row (an id
    /// may repeat), `ispe` is the grid item's own, if any.
    fn grid_of(d: &Donor, rows: usize, cols: usize, (gw, gh): (u16, u16), cells: &[u16], ispe: Option<(u32, u32)>) -> Vec<u8> {
        let mut props = d.props.clone();
        let k = props.len() as u8;
        let ix: Vec<u8> = (1..=k).collect();
        let mut items = vec![];
        if let Some((w, h)) = ispe {
            props.push(ispe_box(w, h));
            items.push(item(1, b"grid", &grid_payload(rows, cols, gw, gh), &[k + 1]));
        } else {
            items.push(item(1, b"grid", &grid_payload(rows, cols, gw, gh), &[]));
        }
        let mut seen: Vec<u16> = vec![];
        for &t in cells {
            if !seen.contains(&t) {
                seen.push(t);
                items.push(item(t, b"av01", &d.data, &ix));
            }
        }
        container(1, &items, &props, &[(*b"dimg", 1, cells.to_vec())])
    }

    fn pixel(d: &Decoded, x: usize, y: usize) -> [f32; 3] {
        d.image.data[y * d.width as usize + x]
    }

    #[test]
    fn a_grid_places_its_tiles_and_crops_to_the_output_size() {
        let d = donor(16, 16);
        let one = crate::decode(&single(&d, &[]), opts()).unwrap();
        // four distinct tiles, 32 × 32
        let f = grid_of(&d, 2, 2, (32, 32), &[2, 3, 4, 5], Some((32, 32)));
        assert_eq!(header(&f).unwrap(), (32, 32, 1));
        let g = crate::decode(&f, opts()).unwrap();
        assert_eq!((g.width, g.height, g.source_width, g.source_height), (32, 32, 32, 32));
        for (x, y) in [(0, 0), (5, 9), (16, 0), (20, 3), (0, 16), (31, 31), (17, 25)] {
            assert_eq!(pixel(&g, x, y), pixel(&one, x % 16, y % 16), "({x}, {y})");
        }
        // the output cut to 24 × 20 (tiles cover it rounded up): the last pixel is the tile's (7, 3)
        let f = grid_of(&d, 2, 2, (24, 20), &[2, 3, 4, 5], None);
        let g = crate::decode(&f, opts()).unwrap();
        assert_eq!((g.width, g.height), (24, 20));
        assert_eq!(pixel(&g, 23, 19), pixel(&one, 7, 3));
    }

    #[test]
    fn a_grid_may_repeat_a_tile_and_decodes_it_once_per_item() {
        let d = donor(16, 16);
        let distinct = crate::decode(&grid_of(&d, 2, 2, (32, 32), &[2, 3, 4, 5], None), opts()).unwrap();
        let repeated = crate::decode(&grid_of(&d, 2, 2, (32, 32), &[2, 2, 2, 2], None), opts()).unwrap();
        assert_eq!(distinct.image.data, repeated.image.data);
        // 4 096 cells of one tile: the cell limit is met and the work is one tile
        let cells = vec![2u16; MAX_GRID_TILES];
        let f = grid_of(&d, 64, 64, (1024, 1024), &cells, None);
        let g = crate::decode(&f, DecodeOptions { max_pixels: 1024 * 1024, ..opts() }).unwrap();
        assert_eq!((g.width, g.height), (1024, 1024));
        // one cell more: 17 × 241 = 4 097
        let f = grid_of(&d, 17, 241, (241 * 16, 17 * 16), &vec![2u16; 17 * 241], None);
        malformed(crate::decode(&f, opts()), "tile limit");
    }

    #[test]
    fn a_grid_is_held_to_the_pixel_budget_by_its_distinct_tiles() {
        let d = donor(16, 16);
        // 17 × 17 canvas under four 16 × 16 tiles: 1 024 tile pixels. The budget is twice max_pixels, so 512 passes and 511 does not.
        let distinct = grid_of(&d, 2, 2, (17, 17), &[2, 3, 4, 5], None);
        crate::decode(&distinct, DecodeOptions { max_pixels: 512, ..opts() }).unwrap();
        malformed(crate::decode(&distinct, DecodeOptions { max_pixels: 511, ..opts() }), "limit");
        // the same four cells over two items are 512 tile pixels: 511 passes
        let repeated = grid_of(&d, 2, 2, (17, 17), &[2, 3, 2, 3], None);
        crate::decode(&repeated, DecodeOptions { max_pixels: 511, ..opts() }).unwrap();
        // a grid of 4 096 distinct tiles over one file's worth of data (every item shares the first's bytes) is more item data than the file has
        let mut props = d.props.clone();
        let ix: Vec<u8> = (1..=props.len() as u8).collect();
        let mut items = vec![item(1, b"grid", &grid_payload(64, 64, 1024, 1024), &[])];
        let mut first = item(2, b"av01", &d.data, &ix);
        first.reuse = None;
        items.push(first);
        for id in 3..2 + MAX_GRID_TILES as u16 {
            items.push(ItemSpec { id, ty: *b"av01", data: Vec::new(), props: ix.clone(), reuse: Some(1) });
        }
        props.truncate(props.len());
        let cells: Vec<u16> = (2..2 + MAX_GRID_TILES as u16).collect();
        let f = container(1, &items, &props, &[(*b"dimg", 1, cells)]);
        malformed(crate::decode(&f, opts()), "item data");
    }

    #[test]
    fn a_grid_must_cover_its_output_size() {
        let d = donor(16, 16);
        let ok = |rows: usize, cols: usize, size: (u16, u16)| crate::decode(&grid_of(&d, rows, cols, size, &vec![2; rows * cols], None), opts());
        // exactly covered, then one column or row short
        assert_eq!(ok(1, 1, (16, 16)).unwrap().width, 16);
        malformed(ok(1, 1, (17, 16)), "do not cover");
        malformed(ok(1, 1, (16, 17)), "do not cover");
        assert_eq!(ok(2, 1, (16, 32)).unwrap().height, 32);
        malformed(ok(2, 1, (16, 33)), "do not cover");
        assert_eq!(ok(1, 3, (48, 16)).unwrap().width, 48);
        malformed(ok(1, 3, (49, 16)), "do not cover");
        // a tiny file declaring a huge canvas under one tile is refused before any of it is allocated
        malformed(ok(1, 1, (22000, 22000)), "do not cover");
    }

    #[test]
    fn tiles_outside_the_output_are_not_decoded() {
        let d = donor(16, 16);
        // the output is one tile; the other three cells name items with no AV1 data in them
        let mut props = d.props.clone();
        let ix: Vec<u8> = (1..=props.len() as u8).collect();
        props.truncate(props.len());
        let items = vec![
            item(1, b"grid", &grid_payload(2, 2, 16, 16), &[]),
            item(2, b"av01", &d.data, &ix),
            item(3, b"av01", &[0xff; 4], &[]),
            item(4, b"av01", &[0xff; 4], &[]),
            item(5, b"av01", &[0xff; 4], &[]),
        ];
        let f = container(1, &items, &props, &[(*b"dimg", 1, vec![2, 3, 4, 5])]);
        let g = crate::decode(&f, opts()).unwrap();
        assert_eq!((g.width, g.height), (16, 16));
        // ... but one that is visible must decode
        let f = container(1, &items, &props, &[(*b"dimg", 1, vec![3, 2, 4, 5])]);
        assert!(crate::decode(&f, opts()).is_err());
    }

    #[test]
    fn grid_tiles_that_differ_are_refused() {
        let (a, b) = (donor(16, 16), donor(32, 16));
        let mut props = a.props.clone();
        props.extend(b.props.clone());
        let ka = a.props.len() as u8;
        let ia: Vec<u8> = (1..=ka).collect();
        let ib: Vec<u8> = (ka + 1..=ka + b.props.len() as u8).collect();
        let items = vec![item(1, b"grid", &grid_payload(1, 2, 32, 16), &[]), item(2, b"av01", &a.data, &ia), item(3, b"av01", &b.data, &ib)];
        let f = container(1, &items, &props, &[(*b"dimg", 1, vec![2, 3])]);
        malformed(crate::decode(&f, opts()), "differ");
        // a tile that is not an AV1 image
        let items = vec![item(1, b"grid", &grid_payload(1, 2, 32, 16), &[]), item(2, b"av01", &a.data, &ia), item(3, b"hvc1", &a.data, &ia)];
        let f = container(1, &items, &props, &[(*b"dimg", 1, vec![2, 3])]);
        malformed(crate::decode(&f, opts()), "not an AV1");
        // the tile count must be rows × columns
        let f = container(1, &items[..2], &props, &[(*b"dimg", 1, vec![2])]);
        malformed(crate::decode(&f, opts()), "tile count");
    }

    /// The donor with its `ispe` box replaced.
    fn declared(d: &Donor, w: u32, h: u32) -> Donor {
        let props = d.props.iter().map(|p| if p.get(4..8) == Some(b"ispe") { ispe_box(w, h) } else { p.clone() }).collect();
        Donor { data: d.data.clone(), props }
    }

    fn mean_green(d: &Decoded) -> f32 {
        d.image.data.iter().map(|p| p[1]).sum::<f32>() / d.image.data.len() as f32
    }

    /// libavif 1.4.2 decodes a picture at the size its `ispe` declares, larger or smaller than the
    /// AV1 picture alike (resampled); so do we, and the header reads the same size.
    #[test]
    fn a_picture_is_resampled_to_its_declared_size() {
        let d = donor(32, 16);
        let whole = mean_green(&crate::decode(&single(&d, &[]), opts()).unwrap());
        // one more or fewer on either side, a swap, upscales, odd sizes under 4:2:0 chroma, a single pixel
        for (w, h) in [(33, 16), (32, 17), (31, 16), (32, 15), (16, 32), (64, 64), (33, 17), (17, 9), (16, 8), (1, 1), (1, 16), (32, 1)] {
            let f = single(&declared(&d, w, h), &[]);
            assert_eq!(header(&f).unwrap(), (w, h, 1), "{w}×{h}");
            let img = crate::decode(&f, opts()).unwrap();
            assert_eq!((img.width, img.height, img.source_width, img.source_height), (w, h, w, h), "{w}×{h}");
            // the picture is the same one at another size: its mean colour stays (resampling cannot
            // move it far; not asked of a strip or a pixel, where the average of sample values is not that of light)
            if w >= 16 && h >= 8 {
                let drift = (mean_green(&img) - whole).abs();
                assert!(drift < 0.05, "{w}×{h}: the mean moved by {drift}");
            }
        }
        // the declared size, not the picture's, is what a crop and a quarter turn work from
        let f = single(&declared(&d, 40, 20), &[clap_box(clap(21, 9, 0, 0)), irot(1)]);
        assert_eq!(header(&f).unwrap(), (9, 21, 1));
        assert_eq!(crate::decode(&f, opts()).unwrap().width, 9);
        // an aperture the picture would hold but the declared size does not is refused
        let f = single(&declared(&d, 16, 8), &[clap_box(clap(21, 9, 0, 0))]);
        malformed(header(&f), "impossible rectangle");
        malformed(crate::decode(&f, opts()), "impossible rectangle");
        // libavif refuses a zero `ispe` too
        for (w, h) in [(0, 16), (32, 0), (0, 0)] {
            let f = single(&declared(&d, w, h), &[]);
            malformed(header(&f), "zero dimension");
            malformed(crate::decode(&f, opts()), "zero dimension");
        }
    }

    /// The target of a resample is sized by the file, so it is held to the budget before it is allocated.
    #[test]
    fn the_declared_size_is_held_to_the_budget() {
        let d = donor(16, 16);
        // the primary item: refused by the declared size before anything is decoded
        let f = single(&declared(&d, 30_000, 30_000), &[]);
        assert!(matches!(crate::decode(&f, DecodeOptions { max_pixels: 1 << 20, ..opts() }), Err(Error::TooLarge(30_000, 30_000))));
        // a tile of a grid whose output is small: refused when its resample is asked for
        let tiles = declared(&d, 30_000, 30_000);
        let ix: Vec<u8> = (1..=tiles.props.len() as u8).collect();
        let f = container(
            1,
            &[item(1, b"grid", &grid_payload(1, 1, 16, 16), &[]), item(2, b"av01", &tiles.data, &ix)],
            &tiles.props,
            &[(*b"dimg", 1, vec![2])],
        );
        assert!(matches!(crate::decode(&f, DecodeOptions { max_pixels: 1 << 20, ..opts() }), Err(Error::TooLarge(30_000, 30_000))));
        // the byte budget counts the planes and the resample's float copies: 30 bytes a pixel
        let f = single(&declared(&d, 32, 32), &[]);
        let at = |max_bytes: u64| crate::decode(&f, DecodeOptions { max_bytes, ..opts() });
        assert!(at(32 * 32 * SCALE_BYTES_PER_PIXEL).is_ok());
        assert!(matches!(at(32 * 32 * SCALE_BYTES_PER_PIXEL - 1), Err(Error::TooLarge(32, 32))));
    }

    /// libavif 1.4.2 reads a grid's output size from its header alone: an `ispe` on the grid item
    /// that is smaller, equal or larger changes nothing (measured on a 2 × 2 grid of 64 × 64 tiles).
    #[test]
    fn a_grids_own_ispe_is_not_consulted() {
        let d = donor(16, 16);
        for ispe in [None, Some((16, 16)), Some((16, 15)), Some((15, 16)), Some((8, 8)), Some((200, 200))] {
            let f = grid_of(&d, 1, 1, (16, 16), &[2], ispe);
            assert_eq!(header(&f).unwrap(), (16, 16, 1), "{ispe:?}");
            let g = crate::decode(&f, opts()).unwrap();
            assert_eq!((g.width, g.height, g.source_width, g.source_height), (16, 16, 16, 16), "{ispe:?}");
        }
    }

    /// A tile whose `ispe` is not its picture's size is resampled to it, and the tiles lay out at
    /// the `ispe` size: libavif 1.4.2 places the second 64-wide tile of a patched grid at 80 when its
    /// `ispe` says 80, and refuses the grid when the tiles, so sized, do not cover the output.
    #[test]
    fn grid_tiles_are_resampled_to_their_declared_size() {
        let d = donor(16, 16);
        let grid = |tile: u32, rows: usize, cols: usize, out: u16| {
            let t = declared(&d, tile, tile);
            let ix: Vec<u8> = (1..=t.props.len() as u8).collect();
            let cells: Vec<u16> = (2..2 + (rows * cols) as u16).collect();
            let mut items = vec![item(1, b"grid", &grid_payload(rows, cols, out, out), &[])];
            items.extend(cells.iter().map(|&i| item(i, b"av01", &t.data, &ix)));
            container(1, &items, &t.props, &[(*b"dimg", 1, cells)])
        };
        // tiles declared larger than their pictures, and smaller
        for (tile, out) in [(24, 16), (24, 40), (20, 40), (12, 24), (18, 33)] {
            let f = grid(tile, 2, 2, out);
            assert_eq!(header(&f).unwrap(), (u32::from(out), u32::from(out), 1), "tile {tile}, output {out}");
            let g = crate::decode(&f, opts()).unwrap();
            assert_eq!((g.width, g.height), (u32::from(out), u32::from(out)), "tile {tile}, output {out}");
        }
        // tiles that, at their declared size, fall short of the output
        malformed(crate::decode(&grid(12, 2, 2, 25), opts()), "do not cover");
        malformed(crate::decode(&grid(8, 1, 1, 16), opts()), "do not cover");
        // a tile with a zero `ispe`
        malformed(crate::decode(&grid(0, 1, 1, 16), opts()), "zero dimension");
    }

    #[test]
    fn the_byte_budget_and_pixel_limit_hold_at_their_boundaries() {
        let d = donor(16, 16);
        let f = single(&d, &[]);
        let at = |max_pixels: u64, max_bytes: u64| crate::decode(&f, DecodeOptions { max_pixels, max_bytes, ..opts() });
        // 256 pixels: strictly more than the limit is refused, the limit itself is not
        assert!(at(256, u64::MAX).is_ok());
        assert!(matches!(at(255, u64::MAX), Err(Error::TooLarge(16, 16))));
        // the planes (6 bytes a pixel at most) and one 16-bit RGB picture (6): 12 a pixel
        assert!(at(u64::MAX, 256 * 12).is_ok());
        assert!(matches!(at(u64::MAX, 256 * 12 - 1), Err(Error::TooLarge(16, 16))));
        // a grid's canvas at 16 bits: 6 bytes a pixel over 32 × 32
        let g = grid_of(&d, 2, 2, (32, 32), &[2, 3, 4, 5], None);
        let gat = |max_bytes: u64| crate::decode(&g, DecodeOptions { max_bytes, ..opts() });
        assert!(gat(32 * 32 * 6).is_ok());
        assert!(matches!(gat(32 * 32 * 6 - 1), Err(Error::TooLarge(32, 32))));
        // an HDR picture is held as f32: 12 bytes a pixel for the result, 18 with the planes
        let rgb: Vec<f32> = (0..16 * 16 * 3).map(|i| (i % 7) as f32 * 0.1).collect();
        let hdr = encode_avif_hdr(16, 16, &rgb, 90, 10, &EncodeMeta::default(), HdrTransfer::Pq).unwrap();
        let hat = |max_bytes: u64| crate::decode(&hdr, DecodeOptions { max_bytes, ..opts() });
        assert!(hat(256 * 18).is_ok());
        assert!(matches!(hat(256 * 18 - 1), Err(Error::TooLarge(16, 16))));
    }

    #[test]
    fn pq_and_hlg_reference_levels_decode_to_sdr_white() {
        // BT.2408: 203 cd/m² is 58.07 % of the PQ signal range and 75 % of the HLG one (a 1000 cd/m² display)
        let mut pq = [0.5807f32; 6];
        to_linear(&mut pq, 2, 16);
        close(&pq, &[1.0; 6], 0.01);
        let mut hlg = [0.75f32; 6];
        to_linear(&mut hlg, 2, 18);
        close(&hlg, &[1.0; 6], 0.01);
        // black stays black, and the signal peak is above SDR white: PQ 1.0 is 10 000 cd/m², HLG 1.0 is the 1 000 cd/m² peak
        let mut peak = [0.0f32, 0.0, 0.0, 1.0, 1.0, 1.0];
        to_linear(&mut peak, 2, 16);
        close(&peak, &[0.0, 0.0, 0.0, 10000.0 / 203.0, 10000.0 / 203.0, 10000.0 / 203.0], 0.5);
        let mut peak = [1.0f32; 3];
        to_linear(&mut peak, 1, 18);
        close(&peak, &[1000.0 / 203.0; 3], 0.05);
    }

    #[test]
    fn gain_map_codes_follow_the_items_range() {
        // full range: the whole sample range is 0..255
        assert_eq!([0u16, 128, 255].map(|v| gain_code(v, 8, true)), [0, 128, 255]);
        assert_eq!([0u16, 512, 1023].map(|v| gain_code(v, 10, true)), [0, 128, 255]);
        // limited range: 16..235 (64..940 at 10 bits) is the whole 0..255, outside it clamps
        assert_eq!([0u16, 16, 126, 235, 255].map(|v| gain_code(v, 8, false)), [0, 0, 128, 255, 255]);
        assert_eq!([0u16, 64, 502, 940, 1023].map(|v| gain_code(v, 10, false)), [0, 0, 128, 255, 255]);
    }

    #[test]
    fn an_animated_avif_is_unsupported() {
        let b = b"\0\0\0\x14ftypavis\0\0\0\0avis\0\0\0\x08moov";
        assert!(matches!(header(b), Err(Error::Unsupported(Format::Avif, _))));
    }
}
