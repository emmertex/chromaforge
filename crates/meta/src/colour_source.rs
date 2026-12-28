//! What a file says about its source colour: the bit depth per channel, the colour model and the name of the embedded
//! ICC profile. Read from the headers, never from the pixels, for the smart-album fields Bits Per Channel, Source Color
//! Mode and Source Color Profile.
//!
//! [`read`] understands JPEG, PNG, WebP, GIF, BMP, PSD/PSB, TIFF, OpenEXR and the HEIF/AVIF container. JPEG XL needs its
//! codestream parsed (`lcc_codecs`), and a raw file is a [`ColourModel::Raw`] whose depth the raw reader knows
//! (`lcc_raw`): the engine joins those. Every reader slices with `get`, bounds its loops and reads a cut-short file as
//! far as it goes, so hostile input yields `None` or a partial answer, never a panic.

use lcc_tiff::{Tiff, tags};
use serde::{Deserialize, Serialize};

/// Bumped when [`read`] learns something new, so photos recorded as "nothing found" are looked at again.
pub const READER_VERSION: u8 = 1;

/// The profile name Lightroom shows for a PNG that carries only an `sRGB` chunk.
const SRGB_NAME: &str = "sRGB IEC61966-2.1";

/// Longest profile name kept, in characters.
const MAX_NAME: usize = 256;

/// The file's colour model. [`ColourModel::Raw`] is a colour filter array (a raw file's photometric 32803 or 34892).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ColourModel {
    Rgb,
    Gray,
    Cmyk,
    Lab,
    Raw,
    #[default]
    Other,
}

impl ColourModel {
    /// The id a smart-album rule uses.
    pub fn id(self) -> &'static str {
        match self {
            ColourModel::Rgb => "rgb",
            ColourModel::Gray => "gray",
            ColourModel::Cmyk => "cmyk",
            ColourModel::Lab => "lab",
            ColourModel::Raw => "raw",
            ColourModel::Other => "other",
        }
    }

    /// The model of a TIFF `PhotometricInterpretation` (what Lightroom stores as a photo's colour mode).
    pub fn from_photometric(v: u32) -> ColourModel {
        match v {
            0 | 1 => ColourModel::Gray,
            2 | 3 | 6 => ColourModel::Rgb,
            5 => ColourModel::Cmyk,
            8..=10 => ColourModel::Lab,
            32803 | 34892 => ColourModel::Raw,
            _ => ColourModel::Other,
        }
    }
}

/// A photo's source colour, as the file's headers give it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceColour {
    /// Bits per channel; 0 when the file doesn't say.
    #[serde(default)]
    pub bits: u8,
    #[serde(default)]
    pub model: ColourModel,
    /// The embedded ICC profile's name; empty when the file carries none (Lightroom calls that `Untagged`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profile: String,
    /// The [`READER_VERSION`] that read it.
    #[serde(default)]
    pub version: u8,
}

impl SourceColour {
    /// The record for a file that was looked at and says nothing (no recognised header).
    pub fn nothing_found() -> SourceColour {
        SourceColour { version: READER_VERSION, ..Default::default() }
    }
}

fn be16(b: &[u8], p: usize) -> Option<u16> {
    let v = b.get(p..p.checked_add(2)?)?;
    Some(u16::from_be_bytes([*v.first()?, *v.get(1)?]))
}

fn be32(b: &[u8], p: usize) -> Option<u32> {
    let v = b.get(p..p.checked_add(4)?)?;
    Some(u32::from_be_bytes([*v.first()?, *v.get(1)?, *v.get(2)?, *v.get(3)?]))
}

fn le32(b: &[u8], p: usize) -> Option<u32> {
    let v = b.get(p..p.checked_add(4)?)?;
    Some(u32::from_le_bytes([*v.first()?, *v.get(1)?, *v.get(2)?, *v.get(3)?]))
}

/// A profile name as it is shown: no control characters, no surrounding space, at most [`MAX_NAME`] characters.
pub fn tidy_profile_name(s: &str) -> String {
    s.trim_matches(|c: char| c == '\0' || c.is_whitespace()).chars().filter(|c| !c.is_control()).take(MAX_NAME).collect()
}

/// The profile's description (its name, as Lightroom lists it): a v2 `textDescriptionType` or a v4
/// `multiLocalizedUnicodeType` `desc` tag. `None` for anything that isn't a profile with a readable description.
pub fn icc_description(icc: &[u8]) -> Option<String> {
    if icc.get(36..40)? != b"acsp" {
        return None;
    }
    let count = be32(icc, 128)?.min(1000) as usize;
    for i in 0..count {
        let at = 132usize.checked_add(i.checked_mul(12)?)?;
        if icc.get(at..at.checked_add(4)?)? != b"desc" {
            continue;
        }
        let off = be32(icc, at.checked_add(4)?)? as usize;
        let size = be32(icc, at.checked_add(8)?)? as usize;
        let tag = icc.get(off..off.checked_add(size)?)?;
        let name = match tag.get(..4)? {
            b"desc" => {
                let n = be32(tag, 8)? as usize;
                let text = tag.get(12..12usize.checked_add(n)?)?;
                String::from_utf8_lossy(text).into_owned()
            }
            b"mluc" => {
                let records = be32(tag, 8)?.min(64) as usize;
                let width = be32(tag, 12)? as usize;
                if width < 12 {
                    return None;
                }
                // the English record when there is one, else the first
                let mut chosen = None;
                for r in 0..records {
                    let rec = 16usize.checked_add(r.checked_mul(width)?)?;
                    let lang = tag.get(rec..rec.checked_add(2)?)?;
                    if chosen.is_none() || lang == b"en" {
                        chosen = Some(rec);
                    }
                }
                let rec = chosen?;
                let len = be32(tag, rec.checked_add(4)?)? as usize;
                let from = be32(tag, rec.checked_add(8)?)? as usize;
                let units: Vec<u16> = tag.get(from..from.checked_add(len)?)?.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
                String::from_utf16_lossy(&units)
            }
            _ => return None,
        };
        let name = tidy_profile_name(&name);
        return (!name.is_empty()).then_some(name);
    }
    None
}

fn profile_of(icc: Option<Vec<u8>>) -> String {
    icc.as_deref().and_then(icc_description).unwrap_or_default()
}

/// Read the source colour of `bytes`, or `None` when the format isn't one this reads (JPEG XL and raw files are the
/// callers'; see the module docs). A file cut short is read as far as it goes.
pub fn read(bytes: &[u8]) -> Option<SourceColour> {
    let found = if bytes.starts_with(&[0xff, 0xd8]) {
        jpeg(bytes)
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        png(bytes)
    } else if bytes.get(..4) == Some(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some(SourceColour { bits: 8, model: ColourModel::Rgb, profile: profile_of(crate::embedded(bytes).icc), version: 0 })
    } else if bytes.starts_with(b"GIF8") || bytes.starts_with(b"BM") {
        // palette and 8-bit-per-channel formats, with no profile this reads
        Some(SourceColour { bits: 8, model: ColourModel::Rgb, ..Default::default() })
    } else if bytes.starts_with(b"8BPS") {
        psd(bytes)
    } else if bytes.starts_with(&[0x76, 0x2f, 0x31, 0x01]) {
        exr(bytes)
    } else if bytes.get(4..8) == Some(b"ftyp") {
        isobmff(bytes)
    } else if Tiff::sniff(bytes).is_some() {
        tiff(bytes)
    } else {
        None
    }?;
    Some(SourceColour { version: READER_VERSION, ..found })
}

fn jpeg(b: &[u8]) -> Option<SourceColour> {
    let mut p = 2usize;
    let mut sof = None;
    for _ in 0..4096 {
        if b.get(p) != Some(&0xff) {
            p = p.checked_add(1)?;
            if p >= b.len() {
                break;
            }
            continue;
        }
        let m = *b.get(p.checked_add(1)?)?;
        if m == 0xff || m == 0x00 || m == 0x01 || (0xd0..=0xd8).contains(&m) {
            p = p.checked_add(if m == 0xff { 1 } else { 2 })?;
            continue;
        }
        if m == 0xd9 || m == 0xda {
            break;
        }
        let len = be16(b, p.checked_add(2)?)? as usize;
        if (0xc0..=0xcf).contains(&m) && !matches!(m, 0xc4 | 0xc8 | 0xcc) {
            let seg = b.get(p.checked_add(4)?..p.checked_add(2)?.checked_add(len)?)?;
            sof = Some((*seg.first()?, *seg.get(5)?));
            break;
        }
        p = p.checked_add(2)?.checked_add(len)?;
    }
    let (bits, comps) = sof?;
    let model = match comps {
        1 => ColourModel::Gray,
        3 => ColourModel::Rgb,
        4 => ColourModel::Cmyk,
        _ => ColourModel::Other,
    };
    Some(SourceColour { bits, model, profile: profile_of(crate::embedded(b).icc), version: 0 })
}

fn png(b: &[u8]) -> Option<SourceColour> {
    if b.get(12..16)? != b"IHDR" {
        return None;
    }
    let depth = *b.get(24)?;
    let (bits, model) = match *b.get(25)? {
        0 | 4 => (depth, ColourModel::Gray),
        3 => (8, ColourModel::Rgb),
        _ => (depth, ColourModel::Rgb),
    };
    let mut profile = profile_of(crate::embedded(b).icc);
    if profile.is_empty() {
        // an `sRGB` chunk before the image data stands for the standard sRGB profile
        let mut p = 8usize;
        for _ in 0..256 {
            let (Some(len), Some(kind)) = (be32(b, p), b.get(p.saturating_add(4)..p.saturating_add(8))) else { break };
            if kind == b"IDAT" || kind == b"IEND" {
                break;
            }
            if kind == b"sRGB" {
                profile = SRGB_NAME.to_string();
                break;
            }
            p = match p.checked_add(12).and_then(|q| q.checked_add(len as usize)) {
                Some(q) => q,
                None => break,
            };
        }
    }
    Some(SourceColour { bits, model, profile, version: 0 })
}

fn psd(b: &[u8]) -> Option<SourceColour> {
    let depth = be16(b, 22)?;
    let model = match be16(b, 24)? {
        1 | 8 => ColourModel::Gray,
        2 | 3 => ColourModel::Rgb,
        4 => ColourModel::Cmyk,
        9 => ColourModel::Lab,
        _ => ColourModel::Other,
    };
    // a file cut short before the resources keeps what the header said
    let profile = psd_profile(b).unwrap_or_default();
    Some(SourceColour { bits: depth.min(255) as u8, model, profile, version: 0 })
}

/// Image resources follow the colour mode data; resource 1039 is the ICC profile.
fn psd_profile(b: &[u8]) -> Option<String> {
    let res_at = 30usize.checked_add(be32(b, 26)? as usize)?;
    let res_len = be32(b, res_at)? as usize;
    let mut p = res_at.checked_add(4)?;
    let stop = p.checked_add(res_len)?.min(b.len());
    for _ in 0..4096 {
        let signature = b.get(p..p.checked_add(4)?);
        if p.checked_add(12)? > stop || !crate::psd::RESOURCE_SIGNATURES.iter().any(|s| signature == Some(&s[..])) {
            break;
        }
        let id = be16(b, p.checked_add(4)?)?;
        // a Pascal-string name, padded to an even length
        let name_len = (*b.get(p.checked_add(6)?)? as usize) + 1;
        let name_len = name_len + (name_len & 1);
        let size_at = p.checked_add(6)?.checked_add(name_len)?;
        let size = be32(b, size_at)? as usize;
        let data = size_at.checked_add(4)?;
        if id == 1039 {
            return Some(profile_of(b.get(data..data.checked_add(size)?).map(<[u8]>::to_vec)));
        }
        p = data.checked_add(size)?.checked_add(size & 1)?;
    }
    None
}

fn tiff(b: &[u8]) -> Option<SourceColour> {
    let t = Tiff::parse(b).ok()?;
    let ifd = t.ifds.first()?;
    let bits = ifd.u64s(tags::BITS_PER_SAMPLE).and_then(|v| v.into_iter().max()).unwrap_or(1).min(255) as u8;
    let model = ColourModel::from_photometric(u32::from(ifd.u16(tags::PHOTOMETRIC).unwrap_or(1)));
    Some(SourceColour { bits, model, profile: profile_of(ifd.bytes(tags::ICC_PROFILE).map(<[u8]>::to_vec)), version: 0 })
}

fn exr(b: &[u8]) -> Option<SourceColour> {
    // magic, version and flags, then attributes: name\0 type\0 size(i32) data, ended by an empty name
    let mut p = 8usize;
    for _ in 0..128 {
        let name_end = p.checked_add(b.get(p..)?.iter().position(|&c| c == 0)?)?;
        if name_end == p {
            break;
        }
        let name = b.get(p..name_end)?;
        let type_start = name_end.checked_add(1)?;
        let type_end = type_start.checked_add(b.get(type_start..)?.iter().position(|&c| c == 0)?)?;
        let size = le32(b, type_end.checked_add(1)?)? as usize;
        let data = type_end.checked_add(5)?;
        if name == b"channels" {
            let list = b.get(data..data.checked_add(size)?)?;
            let (mut bits, mut has_r, mut has_y, mut has_chroma, mut channels) = (0u8, false, false, false, 0u32);
            let mut q = 0usize;
            while q < list.len() && list.get(q) != Some(&0) {
                let end = q.checked_add(list.get(q..)?.iter().position(|&c| c == 0)?)?;
                let channel = list.get(q..end)?;
                has_r |= channel == b"R";
                has_y |= channel == b"Y";
                has_chroma |= channel == b"RY" || channel == b"BY";
                bits = bits.max(match le32(list, end.checked_add(1)?)? {
                    1 => 16,
                    _ => 32,
                });
                channels += 1;
                // pixel type, linear flag and padding, then the two sampling rates
                q = end.checked_add(1 + 4 + 4 + 8)?;
                if channels > 1024 {
                    break;
                }
            }
            // (luminance with chroma differences is a colour picture)
            let model = if has_r || (has_y && has_chroma) {
                ColourModel::Rgb
            } else if has_y {
                ColourModel::Gray
            } else {
                ColourModel::Other
            };
            return Some(SourceColour { bits, model, ..Default::default() });
        }
        p = data.checked_add(size)?;
    }
    None
}

/// The boxes of an ISO base media file in `data`: `(four-character code, payload)`, at most 512.
fn boxes(data: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while out.len() < 512 {
        let (Some(size), Some(kind)) = (be32(data, p), data.get(p.saturating_add(4)..p.saturating_add(8))) else { break };
        let (head, total) = match size {
            0 => (8usize, data.len().saturating_sub(p)),
            1 => match (be32(data, p.saturating_add(8)), be32(data, p.saturating_add(12))) {
                (Some(0), Some(low)) => (16usize, low as usize),
                _ => break,
            },
            n => (8usize, n as usize),
        };
        if total < head {
            break;
        }
        let Some(payload) = data.get(p + head..p.saturating_add(total).min(data.len())) else { break };
        out.push((kind, payload));
        p = p.saturating_add(total);
    }
    out
}

fn child<'a>(list: &[(&[u8], &'a [u8])], kind: &[u8]) -> Option<&'a [u8]> {
    list.iter().find(|(k, _)| *k == kind).map(|(_, v)| *v)
}

/// The `ipco` positions of the primary item's properties (`pitm`, then `ipma`); empty when the file doesn't say.
fn primary_properties(meta: &[(&[u8], &[u8])], iprp: &[(&[u8], &[u8])]) -> Vec<usize> {
    let mut out = Vec::new();
    let Some(primary) = child(meta, b"pitm").and_then(crate::heif::primary_item) else { return out };
    for (_, ipma) in iprp.iter().filter(|(kind, _)| *kind == b"ipma") {
        let narrow_ids = ipma.first() == Some(&0);
        let width = if ipma.get(3).is_some_and(|flags| flags & 1 == 1) { 2 } else { 1 };
        let mut p = 8usize;
        for _ in 0..be32(ipma, 4).unwrap_or(0) {
            let (id, id_len) = if narrow_ids { (be16(ipma, p).map(u32::from), 2) } else { (be32(ipma, p), 4) };
            let count_at = p.saturating_add(id_len);
            let (Some(id), Some(&count)) = (id, ipma.get(count_at)) else { break };
            let from = count_at.saturating_add(1);
            p = from.saturating_add(usize::from(count).saturating_mul(width));
            let Some(associations) = ipma.get(from..p) else { break };
            if id == primary {
                // the top bit marks an essential property; positions count from 1
                out.extend(associations.chunks_exact(width).filter_map(|a| {
                    let index = match *a {
                        [x] => u16::from(x & 0x7f),
                        [high, low] => u16::from_be_bytes([high & 0x7f, low]),
                        _ => 0,
                    };
                    usize::from(index).checked_sub(1)
                }));
                return out;
            }
        }
    }
    out
}

fn isobmff(b: &[u8]) -> Option<SourceColour> {
    let top = boxes(b);
    let meta = child(&top, b"meta")?;
    let inner = boxes(meta.get(4..)?);
    let iprp = boxes(child(&inner, b"iprp")?);
    let props = boxes(child(&iprp, b"ipco")?);
    // the primary item's own properties first; what it doesn't have comes from the file's others
    let own: Vec<(&[u8], &[u8])> = primary_properties(&inner, &iprp).into_iter().filter_map(|i| props.get(i).copied()).collect();
    let has_colr = own.iter().any(|(kind, _)| *kind == b"colr");
    let others = props.iter().filter(|(kind, _)| !(has_colr && *kind == b"colr"));
    let (mut bits, mut channels, mut icc) = (0u8, 0u8, None);
    for (kind, data) in own.iter().chain(others) {
        match *kind {
            // channels, then the depth of each
            b"pixi" if bits == 0 => {
                channels = *data.get(4)?;
                bits = data.get(5..)?.iter().copied().take(8).max().unwrap_or(0);
            }
            b"colr" if icc.is_none() && matches!(data.get(..4), Some(b"prof") | Some(b"rICC")) => icc = data.get(4..).map(<[u8]>::to_vec),
            b"hvcC" if bits == 0 => bits = (*data.get(17)? & 7) + 8,
            b"av1C" if bits == 0 => {
                let flags = *data.get(2)?;
                bits = if flags & 0x40 == 0 {
                    8
                } else if flags & 0x20 != 0 {
                    12
                } else {
                    10
                };
            }
            _ => {}
        }
    }
    let model = if channels == 1 { ColourModel::Gray } else { ColourModel::Rgb };
    Some(SourceColour { bits, model, profile: profile_of(icc), version: 0 })
}

#[cfg(test)]
mod tests;
