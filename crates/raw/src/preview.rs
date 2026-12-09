//! Embedded preview extraction: the largest baseline/progressive JPEG stored in a TIFF-based raw (IFD strips
//! with JPEG compression, `JPEGInterchangeFormat` pointers in any IFD, Nikon/others' maker-note preview IFDs),
//! or a DNG 1.7 JPEG XL preview IFD stored as a single tile/strip (a standalone `.jxl` file, as the spec
//! recommends for previews).

use lcc_tiff::image::chunk_bytes;
use lcc_tiff::tags as t;
use lcc_tiff::{Ifd, Tiff, makernote};

/// Colour space of an embedded JPEG when the enclosing raw supplies it instead of the JPEG.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewColorSpace {
    Srgb,
    AdobeRgb,
}

/// The colour space the raw says its embedded JPEG is in, for a JPEG that declares none itself (no ICC profile,
/// no EXIF), first available first: the Nikon maker-note ColorSpace (0x001e: 1 = sRGB, 2 = Adobe RGB, per Nikon
/// tag documentation); for a Canon CR2 or CR3, the Canon maker-note ColorSpace (0x00b4: 1 = sRGB, 2 = Adobe RGB);
/// the raw's own EXIF ColorSpace (0xA001: 1 = sRGB), or Uncalibrated (0xFFFF) with the Interoperability IFD's
/// InteropIndex "R03", the DCF option file for Adobe RGB (as a Sony body shot in Adobe RGB writes, issue #778; per
/// the Exif and DCF specifications), not for a DNG. This is a fallback only: a JPEG's own ICC/EXIF colour
/// declaration takes precedence.
pub fn embedded_preview_color_space(bytes: &[u8]) -> Option<PreviewColorSpace> {
    let Ok(tiff) = Tiff::parse(bytes) else { return cr3_color_space(bytes) };
    let make = tiff.ifds.first()?.string(t::MAKE).unwrap_or_default();
    // a pixel-shift merge made by this app keeps its first frame's JPEG as its preview and says which space it is in
    if let Some(space) = merged_preview_space(&tiff) {
        return Some(space);
    }
    let exif = tiff.exif()?;
    if make.to_ascii_uppercase().starts_with("NIKON")
        && let Some(space) = nikon_color_space(bytes, &tiff, exif, &make)
    {
        return Some(space);
    }
    // a DNG's EXIF describes the original capture; its previews are rendered by the converter
    if tiff.ifds.first()?.contains(t::DNG_VERSION) {
        return None;
    }
    if make.to_ascii_uppercase().starts_with("CANON")
        && let Some(e) = exif.get(t::MAKER_NOTE)
        && let Some(mn) = makernote::parse_makernote(bytes, e.offset, e.count() as u64, tiff.order, &make)
        && let Some(space) = canon_color_space(&mn.ifd)
    {
        return Some(space);
    }
    match exif.u16(0xA001)? {
        1 => Some(PreviewColorSpace::Srgb),
        0xFFFF if exif.interop.as_deref()?.bytes(0x0001)?.starts_with(b"R03") => Some(PreviewColorSpace::AdobeRgb),
        _ => None,
    }
}

/// The colour space a pixel-shift merge's preview says it is in (`PreviewColorSpace` of its preview IFD, DNG tag
/// 50970: 2 = sRGB, 3 = Adobe RGB); `None` for any other file, DNGs of other writers included.
fn merged_preview_space(tiff: &Tiff) -> Option<PreviewColorSpace> {
    if !tiff.ifds.first()?.bytes(t::XMP).is_some_and(crate::merge_provenance::is_valid) {
        return None;
    }
    tiff.all_ifds().into_iter().find_map(|ifd| match ifd.u16(t::PREVIEW_COLOR_SPACE)? {
        2 => Some(PreviewColorSpace::Srgb),
        3 => Some(PreviewColorSpace::AdobeRgb),
        _ => None,
    })
}

/// A CR3 keeps its EXIF and maker note in `CMT2`/`CMT3` TIFF blocks and its JPEGs carry no EXIF; a body shot in
/// Adobe RGB writes ColorSpace Uncalibrated (0xFFFF) with no Interoperability IFD (issue #2654), so the Canon
/// maker note says which, else an EXIF ColorSpace of sRGB is taken.
fn cr3_color_space(bytes: &[u8]) -> Option<PreviewColorSpace> {
    let cr3 = lcc_meta::cr3::parse_cr3(bytes)?;
    let first = |i: usize| cr3.cmt[i].and_then(|b| Tiff::parse(b).ok()).and_then(|t| t.ifds.into_iter().next());
    if let Some(space) = first(2).and_then(|mn| canon_color_space(&mn)) {
        return Some(space);
    }
    (first(1)?.u16(0xA001)? == 1).then_some(PreviewColorSpace::Srgb)
}

/// The Canon maker-note ColorSpace (0x00b4: 1 = sRGB, 2 = Adobe RGB, per ExifTool's published Canon tag names).
/// A Canon body shot in Adobe RGB writes EXIF ColorSpace Uncalibrated (0xFFFF) with InteropIndex "R98" in a CR2
/// and no Interoperability IFD in a CR3, so the EXIF alone does not say Adobe RGB (issue #2654).
fn canon_color_space(note: &Ifd) -> Option<PreviewColorSpace> {
    match note.u16(0x00b4)? {
        1 => Some(PreviewColorSpace::Srgb),
        2 => Some(PreviewColorSpace::AdobeRgb),
        _ => None,
    }
}

fn nikon_color_space(bytes: &[u8], tiff: &Tiff, exif: &Ifd, make: &str) -> Option<PreviewColorSpace> {
    let e = exif.get(t::MAKER_NOTE)?;
    let mn = makernote::parse_makernote(bytes, e.offset, e.count() as u64, tiff.order, make)?;
    match mn.ifd.u16(0x001e)? {
        1 => Some(PreviewColorSpace::Srgb),
        2 => Some(PreviewColorSpace::AdobeRgb),
        _ => None,
    }
}

/// Whether the camera optimised its embedded JPEG's dynamic range with local tone mapping that the raw data doesn't
/// carry: Sony's Dynamic Range Optimizer (maker note `0xb025`, see `vendor::arw`). Such a JPEG is brighter in its
/// darker regions than the raw developed with the camera's global tone curve. `Some(false)` when the file says it
/// was off, `None` when it doesn't say (other makers, notes without the tag, undocumented values).
pub fn embedded_preview_dynamic_range_optimized(bytes: &[u8]) -> Option<bool> {
    let tiff = Tiff::parse(bytes).ok()?;
    let make = tiff.ifds.first()?.string(t::MAKE)?;
    if !make.trim().to_ascii_uppercase().starts_with("SONY") {
        return None;
    }
    let e = tiff.exif()?.get(t::MAKER_NOTE)?;
    let mn = makernote::parse_makernote(bytes, e.offset, e.count() as u64, tiff.order, &make)?;
    crate::vendor::arw::dynamic_range_optimizer(&mn)
}

/// The first frame (SOF) marker of a JPEG and its position, from the marker segments before the first scan.
fn first_frame(b: &[u8]) -> Option<(u8, usize)> {
    if b.len() < 4 || !b.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut i = 2usize;
    while i.checked_add(4)? <= b.len() {
        if *b.get(i)? != 0xff {
            return None;
        }
        let m = *b.get(i + 1)?;
        if m == 0xff {
            i += 1;
            continue;
        }
        match m {
            0xc0..=0xc3 | 0xc5..=0xc7 | 0xcb | 0xcd..=0xcf => return Some((m, i)),
            0xda | 0xd9 => return None,
            _ => {}
        }
        let len = usize::from(u16::from_be_bytes([*b.get(i + 2)?, *b.get(i + 3)?]));
        i = i.checked_add(2 + len)?;
    }
    None
}

/// Whether `b` looks like a displayable (DCT) JPEG: SOI, and the first SOF marker is not lossless.
fn is_dct_jpeg(b: &[u8]) -> bool {
    first_frame(b).is_some_and(|(m, _)| matches!(m, 0xc0..=0xc2))
}

/// What the first bytes of a candidate JPEG say about whether [`embedded_preview`] takes it as a displayable (DCT) picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameKind {
    /// Its first frame header is a baseline or progressive DCT one: a preview.
    Dct,
    /// Not a JPEG, or its first frame header is another coding (a lossless raw's): never a preview.
    Other,
    /// Starts like a JPEG but its first frame header is not within these bytes: they cannot say.
    Undetermined,
}

/// [`FrameKind`] of a JPEG from its first bytes `head` (a prefix of it, whole or not): what [`is_dct_jpeg`] finds in the
/// whole JPEG when its first frame header lies within `head`.
pub(crate) fn frame_kind(head: &[u8]) -> FrameKind {
    match first_frame(head) {
        Some((0xc0..=0xc2, _)) => FrameKind::Dct,
        Some(_) => FrameKind::Other,
        None if head.starts_with(&[0xff, 0xd8]) => FrameKind::Undetermined,
        None => FrameKind::Other,
    }
}

/// Width, height and component count of a displayable (DCT) JPEG, from its frame header.
pub(crate) fn jpeg_frame(b: &[u8]) -> Option<(u32, u32, u8)> {
    let (_, i) = first_frame(b).filter(|(m, _)| matches!(m, 0xc0..=0xc2))?;
    let at = |k: usize| b.get(i.checked_add(k)?).copied();
    let be16 = |k: usize| Some(u32::from(u16::from_be_bytes([at(k)?, at(k + 1)?])));
    Some((be16(7)?, be16(5)?, at(9)?))
}
fn is_jxl(b: &[u8]) -> bool {
    b.starts_with(&[0xff, 0x0a]) || b.starts_with(&[0, 0, 0, 0x0c, b'J', b'X', b'L', b' ', 0x0d, 0x0a, 0x87, 0x0a])
}

/// Why a byte range of the file is a candidate for [`embedded_preview`], which decides what its first bytes must look like for
/// it to be taken ([`Source::bytes`], [`Source::verdict`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceKind {
    /// A whole JPEG file stored as an undefined-type tag value of more than 1024 bytes (Panasonic's `JpgFromRaw` 0x002e,
    /// Sony's maker-note preview): taken when it starts like a JPEG.
    TagValue,
    /// What a `JPEGInterchangeFormat` / `JPEGInterchangeFormatLength` pair points at.
    Interchange,
    /// The one chunk of an image coded as JPEG (compression 6, 7 or the lossy DNG's 34892) that is not a mask or depth map,
    /// whatever its photometric interpretation.
    Chunk,
    /// The one chunk of a rendered (grey or RGB) JPEG XL image (DNG 1.7): taken when it starts like a JPEG XL file.
    JxlChunk,
    /// Olympus's CameraSettings preview (maker note, `PreviewImageStart` / `PreviewImageLength`).
    CameraSettings,
    /// The strips of an uncompressed RGB image, a Hasselblad 3FR / FFF's only preview ([`crate::vendor::hasselblad`]): read
    /// only for that format, never as a JPEG.
    RgbStrips,
}

/// A byte range `[start, end)` of the file that [`embedded_preview`] may take a preview from (`end` cut to the file).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Source {
    pub kind: SourceKind,
    pub start: u64,
    pub end: u64,
}

/// What a plan makes of a [`Source`] from the first bytes it keeps of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// [`embedded_preview`] may take it as a preview: it must be loaded whole.
    Taken,
    /// It never is one (not a JPEG, a lossless raw's coding): it may be held back.
    Skipped,
    /// The bytes cannot say (a JPEG whose frame header is not in them).
    Undetermined,
}

impl Source {
    /// The candidate's bytes, when its range lies in `data` and its first bytes are what its kind needs (the reader's side of
    /// [`Source::verdict`]: the judgement a candidate has to pass before the largest is chosen).
    fn bytes<'a>(&self, data: &'a [u8]) -> Option<&'a [u8]> {
        let s = data.get(usize::try_from(self.start).ok()?..usize::try_from(self.end).ok()?)?;
        let taken = match self.kind {
            SourceKind::TagValue => s.starts_with(&[0xff, 0xd8]),
            SourceKind::JxlChunk => is_jxl(s),
            SourceKind::Interchange | SourceKind::Chunk | SourceKind::CameraSettings => true,
            SourceKind::RgbStrips => false,
        };
        taken.then_some(s)
    }

    /// Whether [`embedded_preview`] takes this source as a displayable picture, from the first bytes `head` of its range (a
    /// prefix of it, whole or not): the planner's side of the same rule [`Source::bytes`] and the choice of the largest apply
    /// to the whole range.
    pub(crate) fn verdict(&self, head: &[u8]) -> Verdict {
        // a candidate is chosen when it is a DCT JPEG or a JPEG XL file
        let picture = |head: &[u8]| match frame_kind(head) {
            FrameKind::Dct => Verdict::Taken,
            FrameKind::Other if is_jxl(head) => Verdict::Taken,
            FrameKind::Other => Verdict::Skipped,
            FrameKind::Undetermined => Verdict::Undetermined,
        };
        match self.kind {
            SourceKind::RgbStrips => Verdict::Taken,
            SourceKind::JxlChunk if is_jxl(head) => Verdict::Taken,
            SourceKind::JxlChunk => Verdict::Skipped,
            SourceKind::TagValue if !head.starts_with(&[0xff, 0xd8]) => Verdict::Skipped,
            SourceKind::TagValue | SourceKind::Interchange | SourceKind::Chunk | SourceKind::CameraSettings => picture(head),
        }
    }
}

/// What [`find_sources`] found: the ranges a preview may be taken from, and the ranges it had to read to find them.
#[derive(Debug, Default)]
pub(crate) struct Found {
    /// In the order [`embedded_preview`] considers them.
    pub sources: Vec<Source>,
    /// What looking for the sources read of the file beyond its TIFF directories (a maker note's bytes, the directories it
    /// holds and the values of their entries): a plan that has not loaded them has not seen the sources.
    pub reads: Vec<(u64, u64)>,
}

/// The sources one directory holds (`base`: what its offsets are relative to; `data_len`: the file's length), appended to
/// `out`: every undefined-type tag value of more than 1024 bytes, the range `JPEGInterchangeFormat` points at, the one chunk
/// of an image coded as JPEG, and the one chunk of a rendered JPEG XL image.
fn ifd_sources(ifd: &Ifd, base: u64, data_len: u64, out: &mut Vec<Source>) {
    for e in &ifd.entries {
        if matches!(e.value, lcc_tiff::Value::Undefined(_)) && e.count() > 1024 {
            let end = e.offset.saturating_add(e.count() as u64).min(data_len);
            if e.offset <= end {
                out.push(Source { kind: SourceKind::TagValue, start: e.offset, end });
            }
        }
    }
    if let (Some(off), Some(len)) = (ifd.u64(t::JPEG_INTERCHANGE_FORMAT), ifd.u64(t::JPEG_INTERCHANGE_FORMAT_LENGTH)) {
        let start = off.saturating_add(base);
        let end = start.saturating_add(len).min(data_len);
        if start <= end {
            out.push(Source { kind: SourceKind::Interchange, start, end });
        }
    }
    let one_chunk = || {
        let info = ifd.image().ok()?;
        let chunk = info.single_chunk(data_len)?;
        (chunk.offset < data_len).then(|| (chunk.offset, chunk.offset.saturating_add(chunk.len).min(data_len)))
    };
    if matches!(ifd.u16(t::COMPRESSION), Some(6) | Some(7) | Some(34892))
        && !is_mask_or_depth(ifd)
        && let Some((start, end)) = one_chunk()
    {
        out.push(Source { kind: SourceKind::Chunk, start, end });
    }
    // a rendered (RGB or grey, never CFA/LinearRaw/mask) JPEG XL preview in one chunk
    if ifd.u16(t::COMPRESSION) == Some(t::compression::JPEG_XL)
        && matches!(ifd.u16(t::PHOTOMETRIC), Some(t::photometric::BLACK_IS_ZERO | t::photometric::RGB))
        && let Some((start, end)) = one_chunk()
    {
        out.push(Source { kind: SourceKind::JxlChunk, start, end });
    }
}

/// The ranges a parse of `ifd` (whose entries `order` read) looked at: its entry table, the values of its entries that do not
/// fit the entry, and the same of the directories under it.
fn ifd_reads(bytes: &[u8], ifd: &Ifd, order: lcc_tiff::ByteOrder, out: &mut Vec<(u64, u64)>) {
    let len = bytes.len() as u64;
    if let Ok(dir) = lcc_tiff::directory_entries(bytes, ifd.offset, order, false, usize::MAX) {
        // the count, the entries read, and the next-directory pointer
        let table = (dir.read() as u64).saturating_mul(12).saturating_add(2 + 4);
        out.push((ifd.offset, ifd.offset.saturating_add(table).min(len)));
    }
    for e in &ifd.entries {
        let size = (e.count() as u64).saturating_mul(e.field_type().size() as u64);
        if size > 4 {
            out.push((e.offset, e.offset.saturating_add(size).min(len)));
        }
    }
    let children = ifd.sub_ifds.iter().chain(ifd.exif.as_deref()).chain(ifd.gps.as_deref()).chain(ifd.interop.as_deref());
    for child in children {
        ifd_reads(bytes, child, order, out);
    }
}

/// The maker note of `tiff`'s Exif directory: where its bytes are (cut to the file), and what the maker-note parser
/// ([`makernote::parse_makernote`]) makes of them, if it makes anything.
fn maker_note_of(bytes: &[u8], tiff: &Tiff) -> Option<((u64, u64), Option<makernote::MakerNote>)> {
    let e = tiff.exif()?.get(t::MAKER_NOTE)?;
    let span = (e.offset, e.offset.saturating_add(e.count() as u64).min(bytes.len() as u64));
    let make = tiff.find(t::MAKE).and_then(|e| e.value.as_str()).unwrap_or_default();
    Some((span, makernote::parse_makernote(bytes, e.offset, e.count() as u64, tiff.order, &make)))
}

/// What reading `tiff`'s maker note looks at in the file: its bytes, and where the note's parse went from them (its directory,
/// the values of its entries, the directories under it), which for a note whose offsets point outside its own bytes is more than
/// the note. The ranges a reader of the note's tags (Nikon's sensor window) needs loaded; [`find_sources`] lists the same.
pub(crate) fn maker_note_reads(bytes: &[u8], tiff: &Tiff) -> Vec<(u64, u64)> {
    let mut reads = Vec::new();
    if let Some((span, parsed)) = maker_note_of(bytes, tiff) {
        reads.push(span);
        if let Some(mn) = parsed {
            ifd_reads(bytes, &mn.ifd, mn.order, &mut reads);
        }
    }
    reads
}

/// Every byte range [`embedded_preview`] may take a preview from in the TIFF-structured file `bytes` (`tiff` its parse, `format`
/// its probe), and what it read to find them. The one list the reader chooses from and the byte-range planner
/// ([`crate::sparse`]) asks, so the plan keeps loaded whatever a preview may be taken from: the directories' own sources
/// ([`ifd_sources`]), the same in the maker note's directory (offsets relative to the note's base) and in Nikon's PreviewIFD
/// (maker-note tag 0x0011, also relative to it), Olympus's CameraSettings preview, and for a Hasselblad's plain TIFF its
/// uncompressed RGB strips. (The preview this app's Update DNG wrote is one of the directories' chunks; a whole-file scan for a
/// JPEG, the last resort for formats no reader here decodes, is no range and is never planned in part.)
pub(crate) fn find_sources(bytes: &[u8], tiff: &Tiff, format: Option<crate::RawFormat>) -> Found {
    let len = bytes.len() as u64;
    let mut found = Found::default();
    for ifd in tiff.all_ifds() {
        ifd_sources(ifd, 0, len, &mut found.sources);
    }
    // maker-note preview IFDs (e.g. Nikon PreviewIFD 0x0011 holds JPEGInterchangeFormat relative to the note base)
    found.reads.extend(maker_note_reads(bytes, tiff));
    if let Some((_, Some(mn))) = maker_note_of(bytes, tiff) {
        ifd_sources(&mn.ifd, mn.base, len, &mut found.sources);
        if let Some(at) = mn.ifd.u64(0x0011).and_then(|off| mn.base.checked_add(off))
            && let Ok((pifd, _)) = lcc_tiff::parse_ifd_at(bytes, at, mn.order, mn.base, false, &Default::default())
        {
            ifd_sources(&pifd, mn.base, len, &mut found.sources);
            ifd_reads(bytes, &pifd, mn.order, &mut found.reads);
        }
    }
    // Olympus: CameraSettings preview
    if let Some((start, end, settings)) = crate::vendor::orf::preview_range(bytes, tiff) {
        found.sources.push(Source { kind: SourceKind::CameraSettings, start, end });
        ifd_reads(bytes, &settings, tiff.order, &mut found.reads);
    }
    // a Hasselblad's uncompressed RGB images (the preview `hasselblad::rgb_preview` picks among them, wrapped as a TIFF)
    if format == Some(crate::RawFormat::CfaTiff) {
        for ifd in tiff.all_ifds() {
            let Ok(info) = ifd.image() else { continue };
            if info.photometric == t::photometric::RGB && info.compression == t::compression::NONE {
                for c in info.chunks(len) {
                    found.sources.push(Source { kind: SourceKind::RgbStrips, start: c.offset, end: c.offset.saturating_add(c.len).min(len) });
                }
            }
        }
    }
    found
}

/// A transparency or semantic mask (an iPhone ProRAW DNG's sky or skin matte, a grey JPEG of the picture's shape) or a
/// DNG depth map: not a picture of the photo, so never its preview (#1391: a ProRAW DNG whose only other JPEG is its
/// sky matte showed the matte as its thumbnail).
fn is_mask_or_depth(ifd: &Ifd) -> bool {
    const MASK_BITS: u32 = 0x4 | 0x8; // NewSubFileType: transparency mask, depth map (DNG 1.5)
    const PHOTOMETRIC_DEPTH: u16 = 51177;
    ifd.u32(t::NEW_SUBFILE_TYPE).is_some_and(|k| k & MASK_BITS != 0)
        || matches!(ifd.u16(t::PHOTOMETRIC), Some(t::photometric::MASK | PHOTOMETRIC_DEPTH))
}

/// The JPEG of a preview this app's Update DNG wrote into the file ([`crate::dngupdate`]), if there is one.
fn own_preview<'a>(bytes: &'a [u8], tiff: &Tiff) -> Option<&'a [u8]> {
    tiff.all_ifds().into_iter().filter(|i| crate::dngupdate::is_ours(i)).find_map(|i| {
        let info = i.image().ok()?;
        let chunk = info.single_chunk(bytes.len() as u64)?;
        chunk_bytes(bytes, &chunk).filter(|s| is_dct_jpeg(s))
    })
}

/// The largest embedded preview, if any: a JPEG, or (DNG 1.7) a JPEG XL file, or for a Hasselblad 3FR / FFF, which
/// has no JPEG, its uncompressed RGB preview wrapped as a baseline TIFF — all decode with `lcc_codecs::decode`. A
/// preview this app's Update DNG wrote is taken first.
pub fn embedded_preview(bytes: &[u8]) -> Option<Vec<u8>> {
    preview_covering(bytes, None)
}

/// Width and height from the frame header of [`embedded_preview`], when that is a DCT JPEG.
pub(crate) fn embedded_preview_size(bytes: &[u8]) -> Option<(u32, u32)> {
    embedded_preview(bytes).and_then(|j| jpeg_frame(&j)).map(|(w, h, _)| (w, h))
}

/// The smallest embedded JPEG whose long edge is at least `min_edge` and that looks like a copy of the largest preview
/// (its aspect ratio within 1 %, so not a letterboxed or cropped thumbnail, and as many colour components, so not a
/// grey mask or depth map), else [`embedded_preview`]; a preview this app's Update DNG wrote is taken first when
/// its long edge is at least `min_edge`. Only TIFF-based raws keep several: an A7R VI's 1616 × 1080
/// preview is 0.3 MB beside its 9984 × 6656 one (5.6 MB), so a stand-in up to 1616 px decodes about a twentieth of the data.
pub fn embedded_preview_covering(bytes: &[u8], min_edge: u32) -> Option<Vec<u8>> {
    preview_covering(bytes, Some(min_edge))
}

/// Of the DCT JPEGs in `found`, the one with the shortest long edge of at least `min_edge` with `largest`'s aspect
/// ratio (within 1 %) and component count.
fn smallest_covering<'a>(found: &[&'a [u8]], largest: &[u8], min_edge: u32) -> Option<&'a [u8]> {
    let (bw, bh, bc) = jpeg_frame(largest)?;
    let like = |(w, h, c): (u32, u32, u8)| {
        let (a, b) = (u64::from(w) * u64::from(bh), u64::from(h) * u64::from(bw));
        w > 0 && h > 0 && c == bc && a.abs_diff(b) * 100 <= a
    };
    found
        .iter()
        .filter_map(|&s| jpeg_frame(s).filter(|&f| like(f) && f.0.max(f.1) >= min_edge).map(|(w, h, _)| (s, w.max(h))))
        .min_by_key(|&(_, long)| long)
        .map(|(s, _)| s)
}

fn preview_covering(bytes: &[u8], min_edge: Option<u32>) -> Option<Vec<u8>> {
    if bytes.starts_with(b"FUJIFILMCCD-RAW") {
        let j = crate::vendor::raf::header(bytes).ok()?.jpeg?;
        return is_dct_jpeg(j).then(|| trim_eoi(j).to_vec());
    }
    let format = crate::probe(bytes);
    if format == Some(crate::RawFormat::Cr3) {
        // a Canon CR3 keeps its full-size JPEG beside a 1620 px `PRVW` (and a 160 px `THMB`): a
        // thumbnail decodes the small copy, not 45 MP of JPEG (about 150 ms a photo, the grid's
        // "popcorn" on a folder of R5 / R5 C raws)
        if let Some(min) = min_edge
            && let Some(full) = cr3_full_jpeg(bytes)
        {
            let mut found = cr3_preview_box_list(bytes);
            found.push(full);
            if let Some(j) = smallest_covering(&found, full, min) {
                return Some(trim_eoi(j).to_vec());
            }
        }
        return cr3_preview(bytes).map(|j| trim_eoi(j).to_vec());
    }
    if matches!(format, Some(crate::RawFormat::Crw | crate::RawFormat::Mrw | crate::RawFormat::X3f)) {
        return scan_for_jpeg(bytes);
    }
    let tiff = Tiff::parse(bytes).ok()?;
    let mut found: Vec<&[u8]> = find_sources(bytes, &tiff, format).sources.iter().filter_map(|s| s.bytes(bytes)).collect();
    bound_candidates(&mut found, bytes.len());
    // the preview Update DNG Preview & Metadata wrote shows the photo as it was edited: it is the one shown whenever
    // it is large enough for what is asked, even beside a larger camera preview (which shows the photo as shot)
    if let Some(ours) = own_preview(bytes, &tiff)
        && found.contains(&ours)
        && min_edge.is_none_or(|min| jpeg_frame(ours).is_some_and(|(w, h, _)| w.max(h) >= min))
    {
        return Some(trim_eoi(ours).to_vec());
    }
    let largest = found.iter().copied().filter(|s| is_dct_jpeg(s) || is_jxl(s)).max_by_key(|s| s.len());
    let best = min_edge
        .zip(largest)
        .and_then(|(min, big)| smallest_covering(&found, big, min))
        .or(largest)
        .map(|s| if is_jxl(s) { s.to_vec() } else { trim_eoi(s).to_vec() });
    // a TIFF raw whose preview no tag points to: one we can't decode (Leaf MOS), or Epson ERF (in its maker note)
    best.or_else(|| format.filter(|f| !f.is_supported() || *f == crate::RawFormat::Erf).and_then(|_| scan_for_jpeg(bytes)))
        // Hasselblad 3FR / FFF carry no JPEG, only uncompressed RGB images: one wrapped as a baseline TIFF
        .or_else(|| (format == Some(crate::RawFormat::CfaTiff)).then(|| crate::vendor::hasselblad::rgb_preview(&tiff, bytes)).flatten())
}

/// The bytes of candidate previews a header walk may cover in all: 8 times the file, at least 1 MiB.
fn scan_budget(file_len: usize) -> usize {
    file_len.saturating_mul(8).max(1 << 20)
}

/// Drops candidate ranges that repeat an earlier one and those past a shared budget of [`scan_budget`] bytes: the
/// header walks of many directory entries pointing at one long JPEG-like range would otherwise each cost its length.
fn bound_candidates(found: &mut Vec<&[u8]>, file_len: usize) {
    let mut seen = std::collections::HashSet::new();
    let mut left = scan_budget(file_len);
    found.retain(|s| {
        let fresh = seen.insert((s.as_ptr() as usize, s.len()));
        let fits = s.len() <= left;
        if fresh && fits {
            left -= s.len();
        }
        fresh && fits
    });
}

/// The end of the DCT JPEG whose SOI is at `soi` (exclusive index after its EOI) and its component count,
/// walking the marker segments and the entropy-coded data. `None` when it is not a complete, displayable
/// (baseline or progressive) JPEG, so a stray `D8 FF` in other data is rejected. `*reach` is left at
/// the furthest byte looked at (what the walk cost; see [`scan_for_jpeg`]).
/// Where a preview lives in a file, so a caller with a seekable file can read just that part of it.
///
/// Why it exists: a 56 MB Fuji RAF keeps its JPEG in the first 5.6 MB (measured: DSCF9492.RAF at
/// 5.6 MB), so a grid thumbnail or a loupe preview has no reason to pull the remaining 50 MB —
/// which on a network share is the difference between a moment and half a minute. A caller that has
/// only bytes (`wasm`, tests) keeps using [`embedded_preview`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewRange {
    /// Byte offset of the preview in the file.
    pub offset: u64,
    /// Bytes to read at [`Self::offset`]: the container's declared preview extent, which may carry
    /// padding past the preview's end-of-image marker.
    pub window_len: u64,
}

/// The preview's range in the file, when the file's header alone locates it.
///
/// `bytes` is the file's first [`PREVIEW_PREFIX`] bytes (more is fine). `None` means "read the file
/// whole and call [`embedded_preview`]": the formats not covered here (a TIFF-based raw's pointer
/// tag can sit in an IFD the prefix cuts short; CR3 scans box by box) and files whose pointer is
/// damaged.
///
/// The caller reads `[range.offset, range.offset + range.window_len)` and passes those bytes to
/// [`embedded_preview_from_range`], which returns exactly what [`embedded_preview`] returns for the
/// whole file.
///
/// Pass a prefix that actually covers the pointer's range (read [`Self::offset`] +
/// [`Self::window_len`] bytes, or start with [`PREVIEW_PREFIX`] and grow when it is not enough):
/// [`crate::vendor::raf::header`] clamps a slice to the buffer it was given, so a prefix that stops
/// inside the declared extent yields a shorter `window_len` than the file really holds.
pub fn bounded_preview(bytes: &[u8]) -> Option<PreviewRange> {
    if !bytes.starts_with(b"FUJIFILMCCD-RAW") {
        return None;
    }
    let jpeg = crate::vendor::raf::header(bytes).ok()?.jpeg?;
    let offset = (jpeg.as_ptr() as usize).checked_sub(bytes.as_ptr() as usize)?;
    if offset.checked_add(jpeg.len())? > bytes.len() {
        return None;
    }
    Some(PreviewRange { offset: offset as u64, window_len: jpeg.len() as u64 })
}

/// The preview inside `window`, which holds the file's bytes at `[range.offset, range.offset +
/// range.window_len)`: the counterpart of [`bounded_preview`]. Padding past the end-of-image marker
/// is dropped, exactly as [`embedded_preview`] drops it.
pub fn embedded_preview_from_range(window: &[u8], range: PreviewRange) -> Option<Vec<u8>> {
    let preview = window.get(..usize::try_from(range.window_len).ok()?)?;
    if !is_dct_jpeg(preview) {
        return None;
    }
    Some(trim_eoi(preview).to_vec())
}

/// How many bytes of a raw file are enough for [`bounded_preview`]: every covered format keeps its
/// preview pointer in a fixed header, well inside this.
pub const PREVIEW_PREFIX: usize = 4096;

fn jpeg_extent(b: &[u8], soi: usize, reach: &mut usize) -> Option<(usize, u8)> {
    let mut i = soi + 2;
    let r = walk_jpeg(b, &mut i);
    *reach = i;
    r
}

fn walk_jpeg(b: &[u8], i: &mut usize) -> Option<(usize, u8)> {
    let mut components = None;
    for _ in 0..4096 {
        if *b.get(*i)? != 0xff {
            return None;
        }
        while *b.get(*i)? == 0xff {
            *i += 1;
        }
        let m = *b.get(*i)?;
        *i += 1;
        match m {
            0xd9 => return components.map(|c| (*i, c)),
            0x01 | 0xd0..=0xd8 => continue,
            _ => {}
        }
        let len = usize::from(u16::from_be_bytes([*b.get(*i)?, *b.get(*i + 1)?]));
        if len < 2 {
            return None;
        }
        match m {
            0xc0..=0xc2 => {
                // precision, height, width, component count
                let h = u16::from_be_bytes([*b.get(*i + 3)?, *b.get(*i + 4)?]);
                let w = u16::from_be_bytes([*b.get(*i + 5)?, *b.get(*i + 6)?]);
                if h == 0 || w == 0 || components.is_some() {
                    return None;
                }
                components = Some(*b.get(*i + 7)?);
            }
            0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => return None, // lossless, arithmetic, hierarchical
            _ => {}
        }
        *i += len;
        if m == 0xda {
            // entropy-coded data up to the next marker that is not a stuffed 0xff or a restart
            loop {
                *i += b.get(*i..)?.iter().position(|&x| x == 0xff)?;
                match *b.get(*i + 1)? {
                    0x00 | 0xd0..=0xd7 => *i += 2,
                    0xff => *i += 1,
                    _ => break,
                }
            }
        }
    }
    None
}

/// Last resort for the containers whose structure is not walked (Canon CRW, Minolta MRW, Sigma X3F, TIFF raws
/// with private blocks such as Leaf MOS or Epson ERF): the largest complete colour DCT JPEG stored as a plain
/// byte run in the file. A one-component JPEG is skipped (a Canon PowerShot CRW stores its sensor mosaic as one).
///
/// Evidence: in the Minolta and Epson files the first byte of the stored preview is not `ff` (it is `00`, `02` or
/// `ee`) while the rest is a regular JPEG, so a run is found by its `d8 ff` and starts one byte earlier,
/// with that byte restored to `ff`.
///
/// A crafted file can hold millions of JPEG-like starts whose walks each run to its end: the walks
/// share a budget of eight times the file's size, so the scan stays linear (a real file's candidates
/// fail within a few bytes, or are the preview itself).
fn scan_for_jpeg(data: &[u8]) -> Option<Vec<u8>> {
    let mut best: Option<(usize, usize)> = None;
    let mut at = 1;
    let mut budget = data.len().saturating_mul(8).max(1 << 20);
    while let Some(off) = data.get(at..).and_then(|s| s.iter().position(|&b| b == 0xd8)) {
        let d8 = at + off;
        at = d8 + 1;
        if data.get(d8 + 1) != Some(&0xff) || !matches!(data.get(d8 + 2), Some(0xc0..=0xc4 | 0xdb | 0xe0..=0xef | 0xfe)) {
            continue;
        }
        let start = d8 - 1; // `at` starts at 1, so d8 >= 1
        let mut reach = start;
        let found = jpeg_extent(data, start, &mut reach);
        budget = budget.saturating_sub(reach.saturating_sub(start));
        if budget == 0 {
            break;
        }
        if let Some((end, 3)) = found {
            if best.is_none_or(|(s, e)| end - start > e - s) {
                best = Some((start, end));
            }
            at = end;
        }
    }
    let (start, end) = best?;
    let mut jpeg = data.get(start..end)?.to_vec();
    if let Some(first) = jpeg.first_mut() {
        *first = 0xff;
    }
    Some(jpeg)
}

/// Canon CR3: the full-size JPEG track (see [`lcc_meta::cr3`]), else the `PRVW` / `THMB` boxes.
fn cr3_preview(bytes: &[u8]) -> Option<&[u8]> {
    cr3_full_jpeg(bytes).or_else(|| cr3_preview_boxes(bytes))
}

/// A CR3's full-size JPEG track, when it holds a DCT JPEG.
fn cr3_full_jpeg(bytes: &[u8]) -> Option<&[u8]> {
    let full =
        lcc_meta::cr3::parse_cr3(bytes).and_then(|c| c.tracks.iter().find(|t| t.kind == lcc_meta::cr3::Cr3TrackKind::Jpeg).and_then(|t| t.data));
    full.and_then(|(at, len)| bytes.get(at..at.checked_add(len)?)).filter(|j| is_dct_jpeg(j))
}

/// Canon CR3 (ISO base media file): the `PRVW` box (Laurent Clévy's CR3 notes; layout confirmed on a CC0
/// sample) is `u32 size, "PRVW", u32 0, u16 ?, u16 width, u16 height, u16 ?, u32 jpeg length, JPEG`; the smaller
/// `THMB` box has the same shape. Returns the larger valid one.
/// Marker-walk budget of the CR3 fallback: candidates can overlap (each claiming the rest of the file) and
/// [`is_dct_jpeg`] walks each marker by marker, so walking every candidate would be quadratic in file size.
/// The `THMB`/`PRVW` previews this finds are far below the cap together; once it is spent the scan stops.
const CR3_MAX_WALK: usize = 8 << 20;

fn cr3_preview_boxes(bytes: &[u8]) -> Option<&[u8]> {
    cr3_preview_box_list(bytes).into_iter().max_by_key(|j| j.len())
}

/// The valid JPEGs of a CR3's `PRVW` and `THMB` boxes (the first of each).
fn cr3_preview_box_list(bytes: &[u8]) -> Vec<&[u8]> {
    let mut out: Vec<&[u8]> = Vec::new();
    // the boxes sit before the media data: only that much is searched (the media data is most of
    // the file, and a thumbnail is asked for every photo in view)
    let bytes = bytes.get(..cr3_media_start(bytes)).unwrap_or(bytes);
    let mut walked = 0usize;
    for tag in [b"PRVW", b"THMB"] {
        let mut from = 0;
        while let Some(i) = bytes.get(from..).and_then(|s| s.windows(4).position(|w| w == tag)).map(|p| p + from) {
            from = i + 4;
            let Some(start) = i.checked_sub(4) else { continue };
            let be32 = |at: usize| bytes.get(at..at + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize);
            let (Some(size), Some(len)) = (be32(start), be32(start + 20)) else { continue };
            let j = start + 24;
            // 32-bit box lengths can wrap `usize` on wasm32: check the sums, then slice with `get`
            let (Some(end), Some(lim)) = (j.checked_add(len), start.checked_add(size.max(24))) else { continue };
            if len < 4 || end > lim {
                continue;
            }
            let Some(jpeg) = bytes.get(j..end) else { continue };
            // One that doesn't fit the budget left is skipped; a smaller one later may still fit.
            if walked + jpeg.len() > CR3_MAX_WALK {
                continue;
            }
            walked += jpeg.len();
            if is_dct_jpeg(jpeg) {
                out.push(jpeg);
                break;
            }
        }
    }
    out
}

/// Where a CR3's top-level `mdat` box starts (the file's length when there is none, or the boxes
/// stop making sense first): what comes before it holds the metadata and the small previews.
fn cr3_media_start(bytes: &[u8]) -> usize {
    let be32 = |at: usize| bytes.get(at..at.checked_add(4)?).map(|s| u64::from(u32::from_be_bytes([s[0], s[1], s[2], s[3]])));
    let be64 = |at: usize| bytes.get(at..at.checked_add(8)?).map(|s| u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]));
    let mut at = 0usize;
    for _ in 0..64 {
        let Some(size) = be32(at) else { break };
        if bytes.get(at.saturating_add(4)..at.saturating_add(8)) == Some(b"mdat".as_slice()) {
            return at;
        }
        let len = match size {
            0 => break,
            1 => match be64(at.saturating_add(8)) {
                Some(l) => l,
                None => break,
            },
            n => n,
        };
        let Some(next) = usize::try_from(len).ok().filter(|l| *l >= 8).and_then(|l| at.checked_add(l)) else { break };
        at = next;
    }
    bytes.len()
}

/// Trim trailing garbage after the last EOI when a stored length over-reports.
fn trim_eoi(s: &[u8]) -> &[u8] {
    let end = s.windows(2).rposition(|w| w == [0xff, 0xd9]).map(|p| p + 2).unwrap_or(s.len());
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value};

    fn fake_jpeg(n: usize) -> Vec<u8> {
        let mut j = vec![0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 8, 0, 1, 0, 1, 1, 1, 0x11, 0];
        j.extend(std::iter::repeat_n(0x55u8, n));
        j.extend_from_slice(&[0xff, 0xd9]);
        j
    }

    /// Preview extraction only serves single-chunk JPEG-compressed IFDs and asks the `single_chunk` first:
    /// a TIFF whose strip array declares 100 000 one-row strips and no StripByteCounts must not build their
    /// descriptor vector, and of course finds no preview in it.
    #[test]
    fn a_multi_strip_jpeg_ifd_costs_no_descriptor_vector() {
        let mut ifd = IfdBuilder::new();
        ifd.set(t::COMPRESSION, Value::Short(vec![7]));
        ifd.set(t::IMAGE_WIDTH, Value::Long(vec![16]));
        ifd.set(t::IMAGE_LENGTH, Value::Long(vec![100_000]));
        ifd.set(t::ROWS_PER_STRIP, Value::Short(vec![1]));
        ifd.set(t::STRIP_OFFSETS, Value::Byte((0..100_000).map(|i| (i % 255 + 1) as u8).collect()));
        let file = TiffWriter::default().write(&[ifd]).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(embedded_preview(&file)));
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(2)), Ok(None));
    }

    /// CR3 candidates claim overlapping extents: each block's first bytes double as a 40-byte jump marker so
    /// a walk jogs past the next header and reaches the end of the file, making every one of the 9000
    /// candidates walk its whole suffix before the marker-walk budget — quadratic without it. Nothing here
    /// is a JPEG (no frame header), so the answer is `None` either way.
    #[test]
    fn cr3_preview_boxes_stop_walking_when_the_budget_is_spent() {
        // one 256-byte block per candidate, all marker-aligned so walks chain through later blocks:
        // 0..4, size (itself a jump marker of 40 bytes); 4..8, "PRVW"; 20..24, the claimed length
        // (to the file end); 24..28, an SOI plus a marker jumping to the fill at 40; 64..256, a fill of
        // 4-byte markers (`ff 01 00 02`).
        let blocks = 9000usize;
        let total = blocks * 256;
        let mut f = Vec::with_capacity(total);
        for k in 0..blocks {
            let base = k * 256;
            f.extend_from_slice(&[0xff, 0x01, 0x00, 0x26, b'P', b'R', b'V', b'W', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            f.extend_from_slice(&u32::try_from(total - base - 24).unwrap().to_be_bytes());
            f.extend_from_slice(&[0xff, 0xd8, 0x00, 0x24, 0xff, 0x01, 0x00, 0x26, 0, 0, 0, 0, 0, 0, 0, 0]);
            f.resize(base + 64, 0); // 40..64 filler: walks jump over it, so its bytes are free
            for _ in 0..48 {
                f.extend_from_slice(&[0xff, 0x01, 0x00, 0x02]);
            }
        }
        assert_eq!(f.len(), total);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(cr3_preview_boxes(&f).map(|s| s.len())));
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(2)), Ok(None), "no PRVW candidate is a JPEG");
    }

    /// Nikon's PreviewIFD (maker-note tag 0x0011) holds its `JPEGInterchangeFormat` relative to the note's own TIFF header,
    /// which is not the file's start: a NEF whose maker note sits well into the file shows that preview only when the offset
    /// is taken from the note's base. `jpeg` is placed inside the note after its two directories; returns the file.
    fn nikon_note_with_preview_ifd(jpeg: &[u8]) -> Vec<u8> {
        // the note: `Nikon\0`, a version, then a TIFF header at 10 (the base every offset in it is relative to), the note's IFD
        // (one entry, the PreviewIFD pointer), the PreviewIFD (two entries) and the JPEG
        let (preview_ifd, jpeg_at) = (26u32, 56u32);
        let mut note = b"Nikon\0\x02\x10\0\0".to_vec();
        note.extend_from_slice(b"II*\0");
        note.extend_from_slice(&8u32.to_le_bytes());
        note.extend_from_slice(&1u16.to_le_bytes());
        note.extend_from_slice(&0x0011u16.to_le_bytes());
        note.extend_from_slice(&4u16.to_le_bytes());
        note.extend_from_slice(&1u32.to_le_bytes());
        note.extend_from_slice(&preview_ifd.to_le_bytes());
        note.extend_from_slice(&0u32.to_le_bytes());
        note.extend_from_slice(&2u16.to_le_bytes());
        for (tag, value) in [(t::JPEG_INTERCHANGE_FORMAT, jpeg_at), (t::JPEG_INTERCHANGE_FORMAT_LENGTH, jpeg.len() as u32)] {
            note.extend_from_slice(&tag.to_le_bytes());
            note.extend_from_slice(&4u16.to_le_bytes());
            note.extend_from_slice(&1u32.to_le_bytes());
            note.extend_from_slice(&value.to_le_bytes());
        }
        note.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(note.len() as u32, 10 + jpeg_at, "the layout the offsets above name");
        note.extend_from_slice(jpeg);
        let mut exif = IfdBuilder::new();
        exif.set(t::MAKER_NOTE, Value::Undefined(note));
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii("NIKON CORPORATION".into()));
        ifd0.set_child(t::EXIF_IFD, exif);
        TiffWriter::default().write(&[ifd0]).unwrap()
    }

    /// The preview a Nikon maker note's PreviewIFD names comes from the note's base: offsets in it are not the file's
    /// (T02: with the base left out the candidate lands on other bytes and the NEF shows no preview).
    #[test]
    fn a_nikon_preview_ifd_offset_is_relative_to_the_maker_note() {
        let jpeg = sized_jpeg(160, 120, 3, 300);
        let file = nikon_note_with_preview_ifd(&jpeg);
        let tiff = Tiff::parse(&file).unwrap();
        let e = tiff.exif().and_then(|e| e.get(t::MAKER_NOTE)).expect("a maker note");
        let mn = makernote::parse_makernote(&file, e.offset, e.count() as u64, tiff.order, "NIKON CORPORATION").expect("a Nikon note");
        assert!(mn.base >= 10, "the premise: the note's base is {} (not the file's start)", mn.base);
        assert_eq!(embedded_preview(&file).as_deref(), Some(&jpeg[..]), "the JPEG at the PreviewIFD's pointer from the note's base");
        assert_eq!(embedded_preview_covering(&file, 100).as_deref(), Some(&jpeg[..]));
        // a note whose pointer is relative to the file's start instead would name other bytes: no preview there
        let mut wrong = file.clone();
        let at = mn.base as usize + 56;
        wrong[at..at + jpeg.len()].fill(0);
        assert_eq!(embedded_preview(&wrong), None, "the preview is read from where the pointer says, not found by scanning");
    }

    /// A `JPEGInterchangeFormat` whose length runs past the end of the file is a truncated file with a partial JPEG at its
    /// end: the preview is what is there, as it was before the candidate ranges were one function (T08: without the cut to the
    /// file's end the range lies outside it and the partial preview is lost).
    #[test]
    fn an_interchange_length_past_the_end_of_the_file_gives_the_partial_jpeg() {
        let jpeg = sized_jpeg(160, 120, 3, 300);
        let partial = &jpeg[..jpeg.len() / 2];
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::JPEG_INTERCHANGE_FORMAT, Value::Long(vec![0]));
        ifd0.set(t::JPEG_INTERCHANGE_FORMAT_LENGTH, Value::Long(vec![u32::try_from(jpeg.len() + 50_000).unwrap()]));
        let mut file = TiffWriter::default().write(&[ifd0]).unwrap();
        let tiff = Tiff::parse(&file).unwrap();
        let at = file.len() as u32;
        let pos = usize::try_from(tiff.find(t::JPEG_INTERCHANGE_FORMAT).expect("the entry").offset).unwrap();
        let mut field = Vec::new();
        tiff.order.put_u32(&mut field, at);
        file[pos..pos + 4].copy_from_slice(&field);
        file.extend_from_slice(partial);
        assert_eq!(embedded_preview(&file).as_deref(), Some(partial), "the partial JPEG, cut at the file's end");
        // the same length with the JPEG whole and the file ending after it: the whole JPEG
        let mut whole = file[..at as usize].to_vec();
        whole.extend_from_slice(&jpeg);
        assert_eq!(embedded_preview(&whole).as_deref(), Some(&jpeg[..]));
        // an offset past the end of the file names nothing
        let mut beyond = file.clone();
        let mut field = Vec::new();
        tiff.order.put_u32(&mut field, at + 10_000);
        beyond[pos..pos + 4].copy_from_slice(&field);
        assert_eq!(embedded_preview(&beyond), None);
    }

    /// A minimal RAF: the fixed header (JPEG offset/length at 84/88), the JPEG, then a raw tail the
    /// caller must not have to read. `jpeg_len` is written as declared, so a test can claim more than
    /// the JPEG holds the way a padded container does.
    fn raf_fixture(jpeg: &[u8], gap: usize, preamble: usize, declared_len: Option<usize>) -> Vec<u8> {
        let head = 160 + preamble;
        let jpeg_off = head;
        let mut f = vec![0u8; head];
        f[..16].copy_from_slice(b"FUJIFILMCCD-RAW ");
        f[84..88].copy_from_slice(&(jpeg_off as u32).to_be_bytes());
        f[88..92].copy_from_slice(&(declared_len.unwrap_or(jpeg.len()) as u32).to_be_bytes());
        // records directory and raw block are absent (offset 0), which `header` reads as "none"
        f.extend_from_slice(jpeg);
        f.extend(std::iter::repeat_n(0x33u8, gap));
        f
    }

    /// A RAF's preview pointer sits at a fixed offset, so a header-sized prefix locates it and the
    /// caller reads just that range instead of the whole file — the whole point on a network share.
    #[test]
    fn bounded_preview_locates_a_rafs_jpeg_from_the_header_alone() {
        let jpeg = fake_jpeg(5000);
        let file = raf_fixture(&jpeg, 40_000, 0, None);
        // A prefix that covers the pointer's range: header + JPEG, and nothing of the tail.
        let prefix_len = 8192.min(file.len());
        let prefix = &file[..prefix_len];

        let range = bounded_preview(prefix).expect("a RAF's preview is found from its header");
        assert_eq!(range.offset, 160);
        assert_eq!(range.window_len, jpeg.len() as u64);
        assert!(range.offset + range.window_len <= prefix_len as u64, "the prefix covers the whole range: {range:?} of {prefix_len}");
        assert!((range.offset + range.window_len) < file.len() as u64, "the range stops short of the tail: {range:?} of {}", file.len());

        // What the caller reads, and what it holds afterwards: identical to the whole-file answer.
        let window = prefix.get(range.offset as usize..(range.offset + range.window_len) as usize).expect("the range lies inside the prefix");
        let bounded = embedded_preview_from_range(window, range).expect("the range holds the preview");
        assert_eq!(Some(bounded.clone()), embedded_preview(&file));
        assert!(bounded.ends_with(&[0xff, 0xd9]), "the preview ends at its EOI marker");

        // A prefix that stops inside the declared extent is clamped by the container reader. The
        // caller then reads a short window; what comes back is the whole JPEG it holds (the EOI
        // marker is inside), never bytes past the window.
        let short = &file[..2000];
        let clipped = bounded_preview(short).expect("a pointer before the cut is still found");
        assert!(clipped.window_len < jpeg.len() as u64, "clamped: {clipped:?}");
        let window = short.get(clipped.offset as usize..).expect("inside");
        let preview = embedded_preview_from_range(window, clipped).expect("the bytes are a JPEG start");
        // No end-of-image marker inside the window: the bytes come back as they are, exactly as the
        // whole-file path returns an unclosed JPEG. The decoder refuses it later; nothing is invented.
        assert_eq!(preview, window, "an unclosed JPEG is handed on unchanged, never padded");
        assert!(preview.len() <= window.len(), "never past the window");
    }

    /// The preview pointer may sit past the prefix (a long maker-note record before it), and a
    /// container may declare padding after the JPEG: both stay correct, and the padding is dropped.
    #[test]
    fn bounded_preview_handles_a_late_pointer_and_padding() {
        let jpeg = fake_jpeg(300);
        let late = raf_fixture(&jpeg, 0, 9000, None);
        let range = bounded_preview(&late).expect("the whole file is always a valid prefix");
        assert_eq!(range.offset, (160 + 9000) as u64);
        let padded = raf_fixture(&jpeg, 500, 0, Some(jpeg.len() + 500));
        let range = bounded_preview(&padded).expect("a padded extent is still located");
        assert_eq!(range.window_len, (jpeg.len() + 500) as u64);
        let window = padded.get(range.offset as usize..(range.offset + range.window_len) as usize).expect("the window is inside the file");
        let preview = embedded_preview_from_range(window, range).expect("the padding is dropped");
        assert_eq!(preview, embedded_preview(&padded).expect("the whole-file answer agrees"));
        assert!(preview.ends_with(&[0xff, 0xd9]));
    }

    /// Without a usable header or pointer the caller must read the file whole: the answer is `None`,
    /// never a wrong range.
    #[test]
    fn bounded_preview_declines_what_the_header_cannot_answer() {
        let jpeg = fake_jpeg(64);
        let file = raf_fixture(&jpeg, 0, 0, None);
        assert_eq!(bounded_preview(&jpeg), None, "not a raw at all");
        assert_eq!(bounded_preview(b""), None);
        if let Some(short) = file.get(..64) {
            assert_eq!(bounded_preview(short), None, "a header cut short has not shown the pointer yet");
        }
        // a pointer that claims more than the file holds: `header` clamps the slice to the buffer,
        // so the range never runs past the end (no out-of-bounds read can follow from it)
        let mut lying = raf_fixture(&jpeg, 4096, 0, None);
        lying[88..92].copy_from_slice(&(u32::MAX / 2).to_be_bytes());
        let clamped = bounded_preview(&lying).expect("a pointer inside the file is still usable");
        assert!(clamped.offset + clamped.window_len <= lying.len() as u64, "clamped to the file: {clamped:?}");
        // a range the window cannot satisfy yields nothing
        assert_eq!(embedded_preview_from_range(&jpeg, PreviewRange { offset: 0, window_len: u64::MAX }), None);
        // a TIFF-based raw: its pointer tag lives in an IFD this prefix may cut short
        let mut tiff = b"II*\0\x08\0\0\0".to_vec();
        tiff.extend_from_slice(&[0u8; 64]);
        assert_eq!(bounded_preview(&tiff), None);
    }

    /// A range that does not hold a JPEG yields nothing, rather than a truncated image handed on.
    #[test]
    fn a_range_that_does_not_hold_a_jpeg_yields_nothing() {
        let jpeg = fake_jpeg(200);
        let range = PreviewRange { offset: 0, window_len: jpeg.len() as u64 };
        assert_eq!(embedded_preview_from_range(&jpeg, range).as_deref(), Some(&jpeg[..]));
        assert_eq!(embedded_preview_from_range(&jpeg[..10], range), None, "window shorter than the range claims");
        let not_jpeg = vec![0u8; jpeg.len()];
        assert_eq!(embedded_preview_from_range(&not_jpeg, range), None, "not a JPEG");
        assert_eq!(embedded_preview_from_range(&[], PreviewRange { offset: 0, window_len: 0 }), None, "empty window");
    }

    #[test]
    fn picks_largest_dct_jpeg() {
        let small = fake_jpeg(10);
        let big = fake_jpeg(500);
        let lossless = crate::ljpeg::encode(&[1u16; 64], 8, 8, 1, 12, 1, 0);
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::COMPRESSION, Value::Short(vec![6]));
        ifd0.set(t::IMAGE_WIDTH, Value::Long(vec![1]));
        ifd0.set(t::IMAGE_LENGTH, Value::Long(vec![1]));
        ifd0.set_image(ImageData::Strips { rows_per_strip: 1, strips: vec![small.clone()] });
        let mut raw = IfdBuilder::new();
        raw.set(t::COMPRESSION, Value::Short(vec![7]));
        raw.set(t::IMAGE_WIDTH, Value::Long(vec![8]));
        raw.set(t::IMAGE_LENGTH, Value::Long(vec![8]));
        raw.set_image(ImageData::Strips { rows_per_strip: 8, strips: vec![lossless] });
        ifd0.add_sub_ifd(raw);
        let mut sub = IfdBuilder::new();
        sub.set(t::COMPRESSION, Value::Short(vec![7]));
        sub.set(t::IMAGE_WIDTH, Value::Long(vec![2]));
        sub.set(t::IMAGE_LENGTH, Value::Long(vec![2]));
        sub.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![1]));
        sub.set_image(ImageData::Strips { rows_per_strip: 2, strips: vec![big.clone()] });
        ifd0.add_sub_ifd(sub);
        let bytes = TiffWriter::default().write(&[ifd0]).unwrap();
        assert_eq!(embedded_preview(&bytes).unwrap(), big);
        assert!(embedded_preview(b"nope").is_none());
        // CR3: a PRVW box after the ftyp
        let mut cr3 = b"\0\0\0\x18ftypcrx \0\0\0\x01crx isom".to_vec();
        let j = fake_jpeg(300);
        cr3.extend_from_slice(&((24 + j.len()) as u32).to_be_bytes());
        cr3.extend_from_slice(b"PRVW\0\0\0\0\0\x01\x06\x54\x04\x38\0\x01");
        cr3.extend_from_slice(&(j.len() as u32).to_be_bytes());
        cr3.extend_from_slice(&j);
        assert_eq!(embedded_preview(&cr3).unwrap(), j);
        for n in 0..cr3.len() {
            let _ = embedded_preview(&cr3[..n]);
        }
    }

    /// #2569: `PRVW` box and JPEG lengths near `u32::MAX` (which wrap `usize` on wasm32) find no preview, never panic.
    #[test]
    fn cr3_preview_box_huge_lengths_are_rejected() {
        let j = fake_jpeg(300);
        for (size, len) in [(u32::MAX, u32::MAX), (u32::MAX, u32::MAX - 23), (24 + j.len() as u32, u32::MAX - 3)] {
            let mut cr3 = b"   ftypcrx    crx isom".to_vec();
            cr3.extend_from_slice(&size.to_be_bytes());
            cr3.extend_from_slice(b"PRVW     T8 ");
            cr3.extend_from_slice(&len.to_be_bytes());
            cr3.extend_from_slice(&j);
            assert_eq!(cr3_preview_boxes(&cr3), None, "size {size:#x}, len {len:#x}");
        }
    }

    /// A JPEG like [`fake_jpeg`] whose frame header says `w` x `h` with `nc` components.
    fn sized_jpeg(w: u16, h: u16, nc: u8, n: usize) -> Vec<u8> {
        let mut j = vec![0xff, 0xd8, 0xff, 0xc0, 0x00, 8 + 3 * nc, 8];
        j.extend_from_slice(&h.to_be_bytes());
        j.extend_from_slice(&w.to_be_bytes());
        j.push(nc);
        for c in 0..nc {
            j.extend_from_slice(&[c + 1, 0x11, 0]);
        }
        j.extend(std::iter::repeat_n(0x55u8, n));
        j.extend_from_slice(&[0xff, 0xd9]);
        j
    }

    /// A TIFF raw holding `jpegs` as JPEG-compressed strips: the first in IFD0, the others in sub-IFDs.
    fn tiff_with_jpegs(jpegs: &[&[u8]]) -> Vec<u8> {
        let ifd = |j: &[u8]| {
            let mut ifd = IfdBuilder::new();
            ifd.set(t::COMPRESSION, Value::Short(vec![6]));
            ifd.set(t::IMAGE_WIDTH, Value::Long(vec![1]));
            ifd.set(t::IMAGE_LENGTH, Value::Long(vec![1]));
            ifd.set_image(ImageData::Strips { rows_per_strip: 1, strips: vec![j.to_vec()] });
            ifd
        };
        let mut ifd0 = ifd(jpegs[0]);
        for j in &jpegs[1..] {
            ifd0.add_sub_ifd(ifd(j));
        }
        TiffWriter::default().write(&[ifd0]).unwrap()
    }

    /// #1391: an iPhone ProRAW DNG keeps no preview, only its tiled raw image and a grey sky matte (a one-strip JPEG
    /// in a semantic-mask IFD); the matte is not the photo's preview, so the thumbnail renders the raw instead.
    #[test]
    fn a_semantic_mask_or_depth_map_is_never_the_preview() {
        let photo = sized_jpeg(1008, 756, 3, 40);
        let matte = sized_jpeg(2016, 1512, 1, 60);
        let tagged = |j: &[u8], subfile: u32, photometric: u16| {
            let mut ifd = IfdBuilder::new();
            ifd.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![subfile]));
            ifd.set(t::COMPRESSION, Value::Short(vec![34892]));
            ifd.set(t::PHOTOMETRIC, Value::Short(vec![photometric]));
            ifd.set(t::IMAGE_WIDTH, Value::Long(vec![1]));
            ifd.set(t::IMAGE_LENGTH, Value::Long(vec![1]));
            ifd.set_image(ImageData::Strips { rows_per_strip: 1, strips: vec![j.to_vec()] });
            ifd
        };
        let write = |subs: Vec<IfdBuilder>| {
            let mut ifd0 = IfdBuilder::new();
            ifd0.set(t::IMAGE_WIDTH, Value::Long(vec![1]));
            for s in subs {
                ifd0.add_sub_ifd(s);
            }
            TiffWriter::default().write(&[ifd0]).unwrap()
        };
        let only_matte = write(vec![tagged(&matte, t::SUBFILE_SEMANTIC_MASK, t::photometric::MASK)]);
        assert_eq!(embedded_preview(&only_matte), None, "the sky matte is not a preview");
        assert_eq!(embedded_preview_covering(&only_matte, 100), None);
        let depth = write(vec![tagged(&matte, 8, 51177)]);
        assert_eq!(embedded_preview(&depth), None, "nor is a depth map");
        let both = write(vec![tagged(&matte, t::SUBFILE_SEMANTIC_MASK, t::photometric::MASK), tagged(&photo, 1, 6)]);
        assert_eq!(embedded_preview(&both).unwrap(), photo, "a real preview beside it still wins, though smaller");
    }

    /// A stand-in decodes the smallest JPEG that covers its box and shows the same picture as the largest: not a
    /// thumbnail of another shape (a letterboxed one) or a grey mask, and the largest when no smaller one is big enough.
    #[test]
    fn a_stand_in_takes_the_smallest_covering_jpeg_of_the_same_shape() {
        let (big, small, boxed) = (sized_jpeg(9984, 6656, 3, 500), sized_jpeg(1616, 1080, 3, 50), sized_jpeg(160, 120, 3, 10));
        // a ProRAW DNG keeps grey semantic masks of the picture's shape as JPEGs too
        let mask = sized_jpeg(768, 512, 1, 20);
        let file = tiff_with_jpegs(&[&small, &big, &boxed, &mask]);
        assert_eq!(embedded_preview(&file).unwrap(), big, "unchanged: the largest");
        assert_eq!(embedded_preview_covering(&file, 1600).unwrap(), small, "1616 px covers a 1600 px box");
        assert_eq!(embedded_preview_covering(&file, 1616).unwrap(), small);
        assert_eq!(embedded_preview_covering(&file, 1617).unwrap(), big, "too small: the largest");
        assert_eq!(embedded_preview_covering(&file, u32::MAX).unwrap(), big);
        assert_eq!(embedded_preview_covering(&file, 100).unwrap(), small, "the 4:3 thumbnail and the grey mask are not this picture");
        // a small copy of the same shape (within 1 %) is taken
        let thumb = sized_jpeg(160, 107, 3, 10);
        let file = tiff_with_jpegs(&[&small, &big, &thumb]);
        assert_eq!(embedded_preview_covering(&file, 100).unwrap(), thumb);
        assert_eq!(embedded_preview_covering(&tiff_with_jpegs(&[&big]), 100).unwrap(), big, "one preview: that one");
        for n in (0..file.len()).step_by(7) {
            let _ = embedded_preview_covering(&file[..n], 100);
        }
    }

    /// CR3 with a full-size JPEG track: that JPEG wins over the smaller `PRVW` box.
    #[test]
    fn cr3_prefers_the_full_size_jpeg_track() {
        let bx = |kind: &[u8; 4], body: &[u8]| -> Vec<u8> { [&((body.len() + 8) as u32).to_be_bytes()[..], kind, body].concat() };
        let full = |kind: &[u8; 4], body: &[u8]| bx(kind, &[&[0u8; 4][..], body].concat());
        let (small, big) = (fake_jpeg(300), fake_jpeg(3000));
        let mut file = bx(b"ftyp", b"crx \0\0\0\x01crx isom");
        let mut prvw = b"\0\0\0\0\0\x01\x06\x54\x04\x38\0\x01".to_vec();
        prvw.extend_from_slice(&(small.len() as u32).to_be_bytes());
        prvw.extend_from_slice(&small);
        file.extend(bx(b"PRVW", &prvw));
        // CRAW sample entry: 82 bytes, then a JPEG child box; one sample at `at`
        let mut craw = vec![0u8; 82];
        craw.extend(bx(b"JPEG", &[0; 4]));
        let at = 2048u64;
        let stsd = full(b"stsd", &[&1u32.to_be_bytes()[..], &bx(b"CRAW", &craw)].concat());
        let stsz = full(b"stsz", &[0u32.to_be_bytes(), 1u32.to_be_bytes(), (big.len() as u32).to_be_bytes()].concat());
        let co64 = full(b"co64", &[&1u32.to_be_bytes()[..], &at.to_be_bytes()].concat());
        let trak = bx(b"trak", &bx(b"mdia", &bx(b"minf", &bx(b"stbl", &[stsd, stsz, co64].concat()))));
        file.extend(bx(b"moov", &trak));
        file.resize(at as usize, 0);
        file.extend_from_slice(&big);
        assert_eq!(embedded_preview(&file).unwrap(), big);
        // a track pointing past the end falls back to PRVW
        file.truncate(at as usize + 100);
        assert_eq!(embedded_preview(&file).unwrap(), small);
    }

    /// A minimal CR3 whose Canon box holds `CMT2` (EXIF ColorSpace `exif`) and `CMT3` (maker-note ColorSpace `note`).
    fn cr3_with_color_space(exif: Option<u16>, note: Option<u16>) -> Vec<u8> {
        let bx = |kind: &[u8; 4], body: &[u8]| -> Vec<u8> { [&((body.len() + 8) as u32).to_be_bytes()[..], kind, body].concat() };
        let block = |tag: u16, v: Option<u16>| {
            let ifd = v.map_or_else(
                || IfdBuilder::new().with(t::ISO_SPEED, Value::Short(vec![100])),
                |v| IfdBuilder::new().with(tag, Value::Short(vec![v])),
            );
            TiffWriter::new(lcc_tiff::ByteOrder::Little, false).write(&[ifd]).unwrap()
        };
        let cmt1 =
            TiffWriter::new(lcc_tiff::ByteOrder::Little, false).write(&[IfdBuilder::new().with(t::MAKE, Value::Ascii("Canon".into()))]).unwrap();
        let canon_uuid = [0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48];
        let boxes = [bx(b"CMT1", &cmt1), bx(b"CMT2", &block(0xA001, exif)), bx(b"CMT3", &block(0x00b4, note))].concat();
        let mut file = bx(b"ftyp", b"crx \0\0\0\x01crx isom");
        file.extend(bx(b"moov", &bx(b"uuid", &[&canon_uuid[..], &boxes].concat())));
        file
    }

    /// A CR3 (not TIFF-based) says its preview's colour space in the Canon maker note (`CMT3` 0x00b4), else an
    /// EXIF ColorSpace of sRGB in `CMT2`: an EOS R shot in Adobe RGB writes Uncalibrated with no interop (issue #2654).
    #[test]
    fn cr3_preview_colour_space_comes_from_the_canon_maker_note() {
        use PreviewColorSpace::{AdobeRgb, Srgb};
        let space = |exif, note| embedded_preview_color_space(&cr3_with_color_space(exif, note));
        assert_eq!(space(Some(0xFFFF), Some(2)), Some(AdobeRgb));
        assert_eq!(space(Some(1), Some(1)), Some(Srgb));
        assert_eq!(space(Some(1), Some(2)), Some(AdobeRgb), "the maker note wins");
        assert_eq!(space(Some(1), None), Some(Srgb), "no maker-note value: the EXIF sRGB");
        assert_eq!(space(Some(0xFFFF), Some(0xFFFF)), None, "neither says");
        assert_eq!(space(Some(0xFFFF), None), None);
        assert_eq!(space(None, None), None);
        let f = cr3_with_color_space(Some(0xFFFF), Some(2));
        for n in 0..f.len() {
            let _ = embedded_preview_color_space(&f[..n]);
        }
    }

    /// A CR2 shot in Adobe RGB writes EXIF ColorSpace Uncalibrated with InteropIndex "R98", not "R03": the Canon
    /// maker note (0x00b4) says Adobe RGB (issue #2654). Another make's note is not read for it.
    #[test]
    fn cr2_preview_colour_space_comes_from_the_canon_maker_note() {
        use PreviewColorSpace::{AdobeRgb, Srgb};
        let cr2 = |make: &str, exif_space: u16, note: Option<u16>| {
            let mut exif = IfdBuilder::new();
            exif.set(0xA001, Value::Short(vec![exif_space]));
            exif.set_child(t::INTEROP_IFD, IfdBuilder::new().with(0x0001, Value::Undefined(b"R98".to_vec())));
            if let Some(v) = note {
                // a plain one-entry IFD, its SHORT value inline
                let mut mn = 1u16.to_le_bytes().to_vec();
                mn.extend([0x00b4u16.to_le_bytes(), 3u16.to_le_bytes()].concat());
                mn.extend(1u32.to_le_bytes());
                mn.extend([v.to_le_bytes(), [0, 0]].concat());
                mn.extend(0u32.to_le_bytes());
                exif.set(t::MAKER_NOTE, Value::Undefined(mn));
            }
            let mut ifd0 = IfdBuilder::new().with(t::MAKE, Value::Ascii(make.into()));
            ifd0.set_child(t::EXIF_IFD, exif);
            TiffWriter::new(lcc_tiff::ByteOrder::Little, false).write(&[ifd0]).unwrap()
        };
        assert_eq!(embedded_preview_color_space(&cr2("Canon", 0xFFFF, Some(2))), Some(AdobeRgb));
        assert_eq!(embedded_preview_color_space(&cr2("Canon", 1, Some(1))), Some(Srgb));
        assert_eq!(embedded_preview_color_space(&cr2("Canon", 1, None)), Some(Srgb), "no maker note: the EXIF");
        assert_eq!(embedded_preview_color_space(&cr2("Canon", 0xFFFF, None)), None, "R98 is not Adobe RGB's R03");
        assert_eq!(embedded_preview_color_space(&cr2("Canon", 0xFFFF, Some(0xFFFF))), None);
        assert_eq!(embedded_preview_color_space(&cr2("Leica", 0xFFFF, Some(2))), None, "only a Canon note");
    }

    /// A CR3 whose `PRVW` box holds `prvw` and whose JPEG track holds `big`.
    fn cr3_with(prvw_jpeg: &[u8], big: &[u8]) -> Vec<u8> {
        let bx = |kind: &[u8; 4], body: &[u8]| -> Vec<u8> { [&((body.len() + 8) as u32).to_be_bytes()[..], kind, body].concat() };
        let full = |kind: &[u8; 4], body: &[u8]| bx(kind, &[&[0u8; 4][..], body].concat());
        let mut file = bx(b"ftyp", b"crx \0\0\0\x01crx isom");
        let mut prvw = b"\0\0\0\0\0\x01\x06T\x048\0\x01".to_vec();
        prvw.extend_from_slice(&(prvw_jpeg.len() as u32).to_be_bytes());
        prvw.extend_from_slice(prvw_jpeg);
        file.extend(bx(b"PRVW", &prvw));
        let mut craw = vec![0u8; 82];
        craw.extend(bx(b"JPEG", &[0; 4]));
        let at = 4096u64;
        let stsd = full(b"stsd", &[&1u32.to_be_bytes()[..], &bx(b"CRAW", &craw)].concat());
        let stsz = full(b"stsz", &[0u32.to_be_bytes(), 1u32.to_be_bytes(), (big.len() as u32).to_be_bytes()].concat());
        let co64 = full(b"co64", &[&1u32.to_be_bytes()[..], &at.to_be_bytes()].concat());
        let trak = bx(b"trak", &bx(b"mdia", &bx(b"minf", &bx(b"stbl", &[stsd, stsz, co64].concat()))));
        file.extend(bx(b"moov", &trak));
        file.resize(at as usize, 0);
        file.extend_from_slice(big);
        file
    }

    /// A CR3 thumbnail decodes the 1620 px `PRVW` copy, not the full-size JPEG (PERF-THUMB-FIRST:
    /// 150 ms a photo for the full one); a size the copy can't cover, and the largest preview, are
    /// still the full JPEG; a `PRVW` of another shape is never taken for the picture.
    #[test]
    fn cr3_thumbnails_take_the_smallest_copy_that_covers_them() {
        let (prvw, big) = (sized_jpeg(1620, 1080, 3, 300), sized_jpeg(6000, 4000, 3, 3000));
        let file = cr3_with(&prvw, &big);
        assert_eq!(embedded_preview_covering(&file, 512).unwrap(), prvw);
        assert_eq!(embedded_preview_covering(&file, 1620).unwrap(), prvw);
        assert_eq!(embedded_preview_covering(&file, 2000).unwrap(), big);
        assert_eq!(embedded_preview(&file).unwrap(), big);
        let letterboxed = cr3_with(&sized_jpeg(1620, 1215, 3, 300), &big);
        assert_eq!(embedded_preview_covering(&letterboxed, 512).unwrap(), big, "another shape is not a copy");
        for n in (0..file.len()).step_by(13) {
            let _ = embedded_preview_covering(&file[..n], 512);
        }
    }

    /// A structurally complete DCT JPEG (no real image data): `nc` components, `n` entropy bytes.
    fn scan_jpeg(nc: u8, n: usize) -> Vec<u8> {
        let mut j = vec![0xff, 0xd8, 0xff, 0xdb, 0x00, 0x43, 0x00];
        j.extend(std::iter::repeat_n(8u8, 64));
        j.extend_from_slice(&[0xff, 0xc0, 0x00, 8 + 3 * nc, 8, 0, 16, 0, 24, nc]);
        for c in 0..nc {
            j.extend_from_slice(&[c + 1, 0x11, 0]);
        }
        j.extend_from_slice(&[0xff, 0xda, 0x00, 6 + 2 * nc, nc]);
        for c in 0..nc {
            j.extend_from_slice(&[c + 1, 0]);
        }
        j.extend_from_slice(&[0, 63, 0]);
        j.extend(std::iter::repeat_n(0x55u8, n));
        j.extend_from_slice(&[0xff, 0x00, 0x12, 0xff, 0xd0, 0x34, 0xff, 0xd9]);
        j
    }

    /// A crafted container full of JPEG-like starts (each walk running on through the ones after it)
    /// is scanned in linear time: the walks share a budget (without it this 40 MB file takes about a minute).
    #[test]
    fn a_scan_through_many_fake_jpegs_stays_linear() {
        let mut unit = vec![0u8, 0xd8, 0xff, 0xdb, 0x00, 0x02, 0xff, 0xda, 0x00, 0x02];
        unit.extend(std::iter::repeat_n(0x55u8, 190));
        let mut f = b"\0MRM\0\x01\0\0".to_vec();
        for _ in 0..200_000 {
            f.extend_from_slice(&unit);
        }
        // a quadratic scan takes about a minute here: finishing within the deadline proves the budget
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(scan_for_jpeg(&f));
        });
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(40)), Ok(None), "the scan hung");
    }

    /// Containers found by their magic (CRW, MRW, X3F) give up their largest colour JPEG, found by scanning.
    #[test]
    fn scanned_containers_give_the_largest_colour_jpeg() {
        let (small, big, mosaic) = (scan_jpeg(3, 100), scan_jpeg(3, 900), scan_jpeg(1, 5000));
        let heads: [&[u8]; 3] = [b"II\x1a\0\0\0HEAPCCDR", b"\0MRM\0\x01\0\0", b"FOVb\x02\0\x02\0"];
        for head in heads {
            let mut f = head.to_vec();
            for part in [&small, &mosaic, &big] {
                f.extend_from_slice(&[0xff, 0xd8, 0xff, 0x00, 0x00]); // a stray SOI-like run: not a JPEG
                f.extend_from_slice(part);
                f.extend_from_slice(&[0u8; 7]);
            }
            assert!(crate::probe(&f).is_some(), "{head:?}");
            assert_eq!(embedded_preview(&f).as_deref(), Some(&big[..]), "{head:?}");
            for n in (0..f.len()).step_by(11) {
                let _ = embedded_preview(&f[..n]);
            }
        }
        // a preview whose first byte was overwritten (Minolta and Epson files store 00, 02 or ee there) is restored
        let mut f = b"\0MRM\0\x01\0\0".to_vec();
        f.push(0x02);
        f.extend_from_slice(&big[1..]);
        assert_eq!(embedded_preview(&f).as_deref(), Some(&big[..]));
        // only a one-component JPEG, or none: nothing
        let mut f = b"FOVb\x02\0\x02\0".to_vec();
        f.extend_from_slice(&mosaic);
        assert_eq!(embedded_preview(&f), None);
    }
}

#[cfg(test)]
mod bound_tests {
    #[test]
    fn repeated_and_over_budget_candidates_are_dropped() {
        let data = vec![0u8; 4 << 20];
        let mut found: Vec<&[u8]> = vec![&data[..], &data[..], &data[..]];
        super::bound_candidates(&mut found, data.len());
        assert_eq!(found.len(), 1);
        // overlapping but unequal ranges stop at the shared budget (8 x the file, at least 1 MiB)
        let mut found: Vec<&[u8]> = (1..=64).map(|i| &data[i..]).collect();
        super::bound_candidates(&mut found, data.len());
        assert!(found.len() <= 8 && found.iter().map(|s| s.len()).sum::<usize>() <= 8 * data.len());
    }
}
