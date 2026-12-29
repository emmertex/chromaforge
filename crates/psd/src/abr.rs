//! Photoshop brush files (`.abr`): legacy v1/v2 and sectioned v6+.
//!
//! Clean-room from public format descriptions (GIMP, `ag-psd` notes, Photoshop file observation). BE.
//!
//! ```text
//! v1 / v2   := version u16 (1|2), count u16, count × brush
//! brush     := type u16 (1 computed, 2 sampled), length u32, body[length]
//! computed  := misc u32, spacing u16 (%), diameter u16, roundness u16 (%), angle i16, hardness u16 (%)
//! sampled   := misc u32, spacing u16 (%), [v2: name (u32 length + UTF-16 incl. NUL)],
//!              anti-alias u8, short bounds 4 × i16, bounds 4 × i32 (top, left, bottom, right),
//!              depth u16 (8|16), compression u8 (0 raw, 1 PackBits with a u16 row-length table)
//!
//! v6+       := version u16 (6..=10), subversion u16 (1|2), sections…
//! section   := "8BIM", key [4], length u32, data[length] (padded to 4 bytes)
//! "samp"    := entries: length u32 (padded to 4), Pascal uuid, skip (10 if subversion 1,
//!              264 if 2), bounds 4 × i32, depth i16, compression u8, data
//! "patt"    := patterns as in the `Patt` global block
//! "desc"    := version u32 (16) + ActionDescriptor; key `Brsh` lists `brushPreset` objects
//! "phry"    := version u32 (16) + ActionDescriptor; key `hierarchy` token stream:
//!              `Grup` (`Nm  `, `zuid`) opens folder, `preset` = next `desc` preset, `groupEnd` closes
//! ```
//!
//! Damaged `phry` hierarchies emit warnings and place affected presets at top level.
//! Damaged brushes are skipped with a warning; sizes capped at [`MAX_EDGE`], [`MAX_TOTAL_BYTES`].
//! A tip over a per-brush limit is skipped; running out of the file-wide byte budget stops the
//! parse with an error (every limit but that one is a warning). Counts are capped at
//! [`MAX_BRUSHES`] over the whole file, and a v2 name at [`MAX_NAME_UNITS`] (cut, with a warning).

use crate::compression::{Compression, PlaneLayout, decode_planes, encode_planes};
use crate::descriptor::{Descriptor, Value, VersionedDescriptor};
use crate::error::{PsdError, Result};
use crate::header::Version;
use crate::io::{Reader, WriteExt, read_utf16_name, utf16_units};
use crate::patterns::{PatternBudget, PsdPattern, parse_pattern_block_with, write_pattern_block};

/// Largest sampled tip edge accepted (Photoshop's own limit is 5000 px).
pub const MAX_EDGE: u32 = 8192;
/// Most brushes read from one file: legacy brushes, sampled tips (`samp` entries, damaged ones
/// included) and `desc` presets each stop at this count, over every section of the file.
pub const MAX_BRUSHES: usize = 20_000;
/// Longest v2 brush name kept, in UTF-16 code units (its terminating NUL counts). A longer name is
/// cut there, with a warning; [`write_v12`] never writes one.
pub const MAX_NAME_UNITS: usize = 4096;
/// Cap on decoded sample bytes over the whole file.
pub const MAX_TOTAL_BYTES: usize = 512 << 20;

/// A sampled tip: one grayscale plane where the maximum value is full paint.
#[derive(Debug, Clone, PartialEq)]
pub struct AbrSample {
    /// The uuid that `sampledData` in a preset descriptor refers to (v6+), or empty.
    pub id: String,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bits per sample: 8 or 16.
    pub depth: u16,
    /// Decoded samples, row-major (`width × height × depth / 8` bytes, 16-bit big-endian).
    pub data: Vec<u8>,
}

impl AbrSample {
    /// Samples as 0..1 paint amounts.
    pub fn to_unit(&self) -> Vec<f32> {
        if self.depth == 16 {
            self.data.as_chunks::<2>().0.iter().map(|c| f32::from(u16::from_be_bytes(*c)) / 65535.0).collect()
        } else {
            self.data.iter().map(|&v| f32::from(v) / 255.0).collect()
        }
    }
}

/// A legacy (v1/v2) tip.
#[derive(Debug, Clone, PartialEq)]
pub enum LegacyTip {
    /// Computed elliptical tip.
    Computed {
        /// Diameter in pixels.
        diameter: u16,
        /// 0..100 %.
        hardness: u16,
        /// Degrees.
        angle: i16,
        /// 0..100 %.
        roundness: u16,
    },
    /// Sampled tip.
    Sampled(AbrSample),
}

/// A legacy (v1/v2) brush.
#[derive(Debug, Clone, PartialEq)]
pub struct LegacyBrush {
    /// Name (v2 sampled brushes only; empty otherwise).
    pub name: String,
    /// Spacing in percent of the diameter (0 = spacing off).
    pub spacing: u16,
    /// Anti-aliasing flag (sampled tips).
    pub anti_alias: bool,
    /// The tip.
    pub tip: LegacyTip,
}

/// A parsed brush file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AbrFile {
    /// File version (1, 2, or 6 to 10).
    pub version: u16,
    /// v6+ subversion (1 or 2); 0 for v1/v2.
    pub subversion: u16,
    /// v1/v2 brushes, in file order.
    pub legacy: Vec<LegacyBrush>,
    /// v6+ sampled tips (`samp`), in file order.
    pub samples: Vec<AbrSample>,
    /// v6+ embedded patterns (`patt`), referenced by texture settings.
    pub patterns: Vec<PsdPattern>,
    /// v6+ brush presets: the `brushPreset` objects of the `desc` section, in file order.
    pub presets: Vec<Descriptor>,
    /// v6+ folder of each preset, parallel to [`AbrFile::presets`]: the folder names from the
    /// outermost in, empty for a preset at the top level. Empty when the file has no readable
    /// preset hierarchy (`phry`), i.e. every preset is at the top level.
    pub folders: Vec<Vec<String>>,
    /// Problems that did not stop the parse (skipped brushes, unknown sections…).
    pub warnings: Vec<String>,
}

/// Bytes budget shared by all samples of one file.
struct Budget(usize);

/// The file-wide [`Budget`] is spent. A typed signal: the parse stops (every other limit skips one
/// brush), so nothing matches on a message.
#[derive(Debug)]
struct BudgetExhausted;

impl From<BudgetExhausted> for PsdError {
    fn from(_: BudgetExhausted) -> PsdError {
        PsdError::LimitExceeded("abr samples exceed MAX_TOTAL_BYTES")
    }
}

impl Budget {
    /// Whether `n` more bytes would fit; nothing is spent.
    fn check(&self, n: usize) -> std::result::Result<(), BudgetExhausted> {
        if n > self.0 { Err(BudgetExhausted) } else { Ok(()) }
    }

    fn spend(&mut self, n: usize) -> std::result::Result<(), BudgetExhausted> {
        self.0 = self.0.checked_sub(n).ok_or(BudgetExhausted)?;
        Ok(())
    }
}

/// Why one brush or tip was not read: the whole file's budget is gone (the parse stops), or this
/// one is damaged or over a per-brush limit (skipped with a warning).
enum TipError {
    Budget,
    Skip(PsdError),
}

impl From<PsdError> for TipError {
    fn from(e: PsdError) -> TipError {
        TipError::Skip(e)
    }
}

impl From<BudgetExhausted> for TipError {
    fn from(_: BudgetExhausted) -> TipError {
        TipError::Budget
    }
}

/// Reads bounds (top, left, bottom, right), depth and compression, then the pixel data.
fn read_sample_body(r: &mut Reader<'_>, id: String, budget: &mut Budget) -> std::result::Result<AbrSample, TipError> {
    let (top, left, bottom, right) = (r.i32()?, r.i32()?, r.i32()?, r.i32()?);
    let w = i64::from(right) - i64::from(left);
    let h = i64::from(bottom) - i64::from(top);
    if w <= 0 || h <= 0 {
        return Err(PsdError::invalid(format!("brush sample bounds {w}×{h}")).into());
    }
    if w > i64::from(MAX_EDGE) || h > i64::from(MAX_EDGE) {
        return Err(PsdError::LimitExceeded("brush sample larger than MAX_EDGE").into());
    }
    let (w, h) = (w as u32, h as u32);
    let depth = r.u16()?;
    if depth != 8 && depth != 16 {
        return Err(PsdError::invalid(format!("brush sample depth {depth}")).into());
    }
    let comp = r.u8()?;
    let compression = match comp {
        0 => Compression::Raw,
        1 => Compression::Rle,
        c => return Err(PsdError::Unsupported(format!("brush sample compression {c}")).into()),
    };
    let layout = PlaneLayout { planes: 1, width: w as usize, height: h as usize, depth, version: Version::Psd };
    // The budget is checked before the plane is allocated but spent only for a tip that decodes, so
    // damaged tips that claim large bounds don't use up the file's share.
    let need = layout.decoded_len()?;
    budget.check(need)?;
    let rest = r.bytes(r.remaining())?;
    let data = decode_planes(compression, rest, &layout)?;
    budget.spend(need)?;
    Ok(AbrSample { id, width: w, height: h, depth, data })
}

/// A v2 brush name (u32 unit count, UTF-16 units) and whether it was cut at [`MAX_NAME_UNITS`].
fn read_ucs2(r: &mut Reader<'_>) -> Result<(String, bool)> {
    let n = u64::from(r.u32()?);
    let name = read_utf16_name(r, n, MAX_NAME_UNITS)?;
    Ok((name.text, name.truncated))
}

fn parse_v12(r: &mut Reader<'_>, version: u16, out: &mut AbrFile) -> Result<()> {
    parse_v12_within(r, version, out, &mut Budget(MAX_TOTAL_BYTES))
}

/// A legacy brush header: type and body length.
fn legacy_header(r: &mut Reader<'_>) -> Result<(u16, usize)> {
    let ty = r.u16()?;
    let len = usize::try_from(r.u32()?).map_err(|_| PsdError::LimitExceeded("abr brush length"))?;
    Ok((ty, len))
}

/// [`parse_v12`] with the samples sharing `budget`.
fn parse_v12_within(r: &mut Reader<'_>, version: u16, out: &mut AbrFile, budget: &mut Budget) -> Result<()> {
    let count = r.u16()?;
    let mut stopped = false;
    for i in 0..count {
        if r.is_empty() {
            out.warnings.push(format!("file ends after {i} of {count} brushes"));
            stopped = true;
            break;
        }
        if usize::from(i) >= MAX_BRUSHES {
            out.warnings.push("too many brushes; the rest were skipped".into());
            stopped = true;
            break;
        }
        // A header or body cut short ends the file: the brushes before it are kept, with a warning.
        let Ok((ty, len)) = legacy_header(r) else {
            out.warnings.push(format!("brush {}: truncated", i + 1));
            stopped = true;
            break;
        };
        let Ok(body) = r.bytes(len) else {
            out.warnings.push(format!("brush {}: truncated", i + 1));
            stopped = true;
            break;
        };
        let mut b = Reader::new(body);
        let parsed = (|| -> std::result::Result<Option<LegacyBrush>, TipError> {
            match ty {
                1 => {
                    let _misc = b.u32()?; // not known to hold anything; the writer emits 0
                    let spacing = b.u16()?;
                    let diameter = b.u16()?;
                    let roundness = b.u16()?;
                    let angle = b.u16()? as i16;
                    let hardness = b.u16()?;
                    Ok(Some(LegacyBrush {
                        name: String::new(),
                        spacing,
                        anti_alias: true,
                        tip: LegacyTip::Computed { diameter, hardness, angle, roundness },
                    }))
                }
                2 => {
                    let _misc = b.u32()?;
                    let spacing = b.u16()?;
                    let name = if version == 2 {
                        let (name, cut) = read_ucs2(&mut b)?;
                        if cut {
                            out.warnings.push(format!("brush {}: name longer than {MAX_NAME_UNITS} units was cut", i + 1));
                        }
                        name
                    } else {
                        String::new()
                    };
                    let anti_alias = b.u8()? != 0;
                    b.skip(8)?; // short bounds (superseded by the 32-bit bounds)
                    let s = read_sample_body(&mut b, String::new(), budget)?;
                    Ok(Some(LegacyBrush { name, spacing, anti_alias, tip: LegacyTip::Sampled(s) }))
                }
                other => {
                    out.warnings.push(format!("brush {}: unknown brush type {other} skipped", i + 1));
                    Ok(None)
                }
            }
        })();
        match parsed {
            Ok(Some(lb)) => out.legacy.push(lb),
            Ok(None) => {}
            Err(TipError::Budget) => return Err(BudgetExhausted.into()),
            Err(TipError::Skip(e)) => out.warnings.push(format!("brush {}: {e}; skipped", i + 1)),
        }
    }
    if !stopped && !r.is_empty() {
        out.warnings.push(format!("{} bytes after the {count} brushes the file declares were ignored", r.remaining()));
    }
    Ok(())
}

/// Bytes of a `samp` entry's header block between its uuid and the sample bounds. What they hold
/// is not known (Photoshop writes zeros there, as does [`write_v6`]); read and written at this
/// size only.
fn samp_header_len(subversion: u16) -> usize {
    if subversion == 1 { 10 } else { 264 }
}

/// Reads the `samp` section. `seen` counts the entries examined over every `samp` section of the
/// file (decoded or not), against [`MAX_BRUSHES`].
fn read_samp(data: &[u8], subversion: u16, out: &mut AbrFile, budget: &mut Budget, seen: &mut usize) -> Result<()> {
    let mut r = Reader::new(data);
    let mut stopped = false;
    while r.remaining() >= 4 {
        if *seen >= MAX_BRUSHES {
            out.warnings.push("too many sampled tips; the rest were skipped".into());
            stopped = true;
            break;
        }
        let len = usize::try_from(r.u32()?).map_err(|_| PsdError::LimitExceeded("abr sample length"))?;
        if len == 0 {
            // A zero length ends the section (padding); anything but zeros after it is lost data.
            if r.peek_rest().iter().any(|&b| b != 0) {
                out.warnings.push(format!("sampled tip {}: zero-length entry; the rest were skipped", *seen + 1));
            }
            stopped = true;
            break;
        }
        *seen += 1;
        let n = *seen;
        let padded = len.checked_add(3).ok_or(PsdError::LimitExceeded("abr sample length"))? & !3;
        let body = match r.bytes(padded.min(r.remaining())) {
            Ok(b) if b.len() >= len => b,
            _ => {
                out.warnings.push(format!("sampled tip {n}: truncated"));
                stopped = true;
                break;
            }
        };
        let mut b = Reader::new(body);
        let parsed = (|| -> std::result::Result<AbrSample, TipError> {
            let len = usize::from(b.u8()?);
            let id = String::from_utf8_lossy(b.bytes(len)?).to_string();
            b.skip(samp_header_len(subversion))?;
            read_sample_body(&mut b, id, budget)
        })();
        match parsed {
            Ok(s) => out.samples.push(s),
            Err(TipError::Budget) => return Err(BudgetExhausted.into()),
            Err(TipError::Skip(e)) => out.warnings.push(format!("sampled tip {n}: {e}; skipped")),
        }
    }
    if !stopped && r.peek_rest().iter().any(|&b| b != 0) {
        out.warnings.push("bytes after the last sampled tip were ignored".into());
    }
    Ok(())
}

fn read_desc(data: &[u8], out: &mut AbrFile) {
    match VersionedDescriptor::parse_prefix(data) {
        // Moves the presets out of the parsed descriptor instead of cloning each one.
        Ok((vd, _)) => match vd.descriptor.items.into_iter().find(|(k, _)| k.is("Brsh")).map(|(_, v)| v) {
            Some(Value::List(items)) => {
                // `presets` is file-wide: more than one `desc` section adds to it, up to MAX_BRUSHES.
                let (mut over, mut other) = (0usize, 0usize);
                for v in items {
                    match v {
                        Value::Descriptor(d) if out.presets.len() < MAX_BRUSHES => out.presets.push(d),
                        Value::Descriptor(_) => over += 1,
                        _ => other += 1,
                    }
                }
                if over > 0 {
                    out.warnings.push(format!("too many brush presets; {over} past the first {MAX_BRUSHES} were skipped"));
                }
                if other > 0 {
                    out.warnings.push(format!("brush settings (desc) hold {other} entries that are not brush presets; they were skipped"));
                }
            }
            _ => out.warnings.push("brush settings (desc) hold no brush list".into()),
        },
        Err(e) => out.warnings.push(format!("brush settings (desc) unreadable: {e}")),
    }
}

/// Deepest folder nesting read from or written to a preset hierarchy; deeper folders are merged
/// into their ancestor at this depth.
pub const MAX_FOLDER_DEPTH: usize = 32;
/// Longest folder name kept (characters).
const MAX_FOLDER_NAME: usize = 255;

/// A folder name as the reader keeps it and the writer writes it: trimmed, at most
/// [`MAX_FOLDER_NAME`] characters, and `Group` when nothing is left. Applying it twice changes
/// nothing, so a parsed path writes back as it was read.
fn folder_name(raw: &str) -> String {
    let name: String = raw.trim().chars().take(MAX_FOLDER_NAME).collect();
    let name = name.trim_end();
    if name.is_empty() { "Group".to_string() } else { name.to_string() }
}

/// Most bytes of folder names held across all presets' folder paths (each name also counts its
/// `String`). Presets past it are imported at the top level. 20,000 presets three folders deep
/// with 20-character names take about 3 MB.
const MAX_FOLDER_BYTES: usize = 16 << 20;

/// Reads the `phry` token stream into one folder path per preset (`presets` of them, the count
/// read from `desc`), in order. Paths are built only for those presets, within
/// [`MAX_FOLDER_BYTES`]: a small section can't make the reader allocate more than that. `None`
/// (with a warning) when the section is unreadable.
fn read_phry(data: &[u8], presets: usize, warnings: &mut Vec<String>) -> Option<Vec<Vec<String>>> {
    let vd = match VersionedDescriptor::parse_prefix(data) {
        Ok((vd, _)) => vd,
        Err(e) => {
            warnings.push(format!("brush folders (phry) unreadable: {e}; brushes imported without folders"));
            return None;
        }
    };
    let Some(Value::List(items)) = vd.descriptor.get("hierarchy") else {
        warnings.push("brush folders (phry) hold no hierarchy; brushes imported without folders".into());
        return None;
    };
    let mut stack: Vec<String> = Vec::new();
    // Folders opened past MAX_FOLDER_DEPTH: their `groupEnd`s close nothing on `stack`.
    let mut overflow = 0usize;
    let mut out = Vec::with_capacity(presets.min(MAX_BRUSHES));
    // Preset tokens seen (only counted past `presets`), and the bytes held by `out`'s paths.
    let (mut listed, mut bytes) = (0usize, 0usize);
    let (mut unbalanced, mut too_deep, mut too_big) = (false, false, false);
    // Entries that are not folder or preset tokens.
    let mut unknown = 0usize;
    for v in items {
        let Value::Descriptor(d) = v else {
            unknown = unknown.saturating_add(1);
            continue;
        };
        if d.class_id.is("Grup") {
            if stack.len() >= MAX_FOLDER_DEPTH {
                overflow = overflow.saturating_add(1);
                too_deep = true;
                continue;
            }
            let name = match d.get("Nm  ") {
                Some(Value::Text(t)) => t.to_string_lossy(),
                _ => String::new(),
            };
            stack.push(folder_name(&name));
        } else if d.class_id.is("groupEnd") {
            if overflow > 0 {
                overflow -= 1;
            } else if stack.pop().is_none() {
                unbalanced = true;
            }
        } else if d.class_id.is("preset") {
            listed = listed.saturating_add(1);
            if out.len() >= presets {
                continue;
            }
            let size = stack.iter().map(|n| n.len().saturating_add(size_of::<String>())).fold(0usize, usize::saturating_add);
            match bytes.checked_add(size).filter(|&b| b <= MAX_FOLDER_BYTES) {
                Some(b) if !too_big => {
                    bytes = b;
                    out.push(stack.clone());
                }
                _ => {
                    too_big = true;
                    out.push(Vec::new());
                }
            }
        } else {
            unknown = unknown.saturating_add(1);
        }
    }
    if unknown > 0 {
        warnings.push(format!("brush folders (phry) hold {unknown} entries that are not folders or brushes; they were ignored"));
    }
    if unbalanced {
        warnings.push("brush folders (phry): a folder end without a folder was ignored".into());
    }
    if too_deep {
        warnings.push(format!("brush folders nested deeper than {MAX_FOLDER_DEPTH} levels were merged into their parent"));
    }
    if too_big {
        warnings.push("brush folders (phry) too large; the remaining brushes were imported at the top level".into());
    }
    if listed != presets {
        warnings.push(format!(
            "brush folders (phry) list {listed} brushes but the file holds {presets}; {}",
            if listed > presets { "the extra entries were ignored" } else { "the rest were imported at the top level" }
        ));
        out.resize(presets, Vec::new());
    }
    Some(out)
}

/// Pairs the `phry` section's preset tokens with the presets read from `desc`, in order.
fn apply_hierarchy(out: &mut AbrFile, phry: Option<&[u8]>) {
    let Some(data) = phry else { return };
    let Some(folders) = read_phry(data, out.presets.len(), &mut out.warnings) else { return };
    if folders.iter().any(|f| !f.is_empty()) {
        out.folders = folders;
    }
}

fn parse_v6(r: &mut Reader<'_>, out: &mut AbrFile) -> Result<()> {
    parse_v6_within(r, out, &mut Budget(MAX_TOTAL_BYTES))
}

/// [`parse_v6`] with the samples and patterns sharing `budget`.
fn parse_v6_within(r: &mut Reader<'_>, out: &mut AbrFile, budget: &mut Budget) -> Result<()> {
    out.subversion = r.u16()?;
    if !matches!(out.subversion, 1 | 2) {
        return Err(PsdError::Unsupported(format!("brush file subversion {}", out.subversion)));
    }
    let mut hierarchy = None;
    // Sampled-tip entries examined over every `samp` section.
    let mut seen = 0usize;
    while r.remaining() >= 12 {
        let sig = r.array::<4>()?;
        if &sig != b"8BIM" {
            out.warnings.push(format!("unexpected data at offset {} ignored", r.pos().saturating_sub(4)));
            break;
        }
        let key = r.array::<4>()?;
        let len = usize::try_from(r.u32()?).map_err(|_| PsdError::LimitExceeded("abr section length"))?;
        let data = match r.bytes(len) {
            Ok(d) => d,
            Err(_) => {
                out.warnings.push(format!("section {} truncated", String::from_utf8_lossy(&key)));
                r.bytes(r.remaining())?
            }
        };
        // Sections are padded to 4 bytes; tolerate writers that don't pad.
        let pad = (4 - len % 4) % 4;
        let rest = r.peek_rest();
        if pad > 0 && rest.get(..4) != Some(b"8BIM") && rest.get(pad..pad + 4) == Some(b"8BIM") {
            r.skip(pad)?;
        }
        match &key {
            b"samp" => read_samp(data, out.subversion, out, budget, &mut seen)?,
            b"patt" => {
                // Patterns share the samples' budget, so neither can claim it twice.
                let limit = u64::try_from(budget.0).unwrap_or(u64::MAX);
                let mut patterns = PatternBudget::with_decoded_limit(limit);
                let left = patterns.decoded_left();
                match parse_pattern_block_with(data, &mut patterns) {
                    Ok(p) => {
                        let spent = usize::try_from(left.saturating_sub(patterns.decoded_left())).unwrap_or(usize::MAX);
                        budget.spend(spent)?;
                        out.patterns.extend(p);
                    }
                    Err(e) => out.warnings.push(format!("embedded patterns unreadable: {e}")),
                }
            }
            b"desc" => read_desc(data, out),
            // Read once `desc` gives the preset count; `phry` may come first.
            b"phry" => {
                if hierarchy.replace(data).is_some() {
                    out.warnings.push("a second brush folder section (phry) replaced the first".into());
                }
            }
            // Tool presets: not needed for the brushes.
            b"lPdc" => {}
            k => out.warnings.push(format!("section {} ignored", String::from_utf8_lossy(k))),
        }
    }
    apply_hierarchy(out, hierarchy);
    Ok(())
}

/// Parses an `.abr` file.
pub fn parse(data: &[u8]) -> Result<AbrFile> {
    let mut r = Reader::new(data);
    let version = r.u16()?;
    let mut out = AbrFile { version, ..Default::default() };
    match version {
        1 | 2 => parse_v12(&mut r, version, &mut out)?,
        6..=10 => parse_v6(&mut r, &mut out)?,
        v => return Err(PsdError::Unsupported(format!("brush file version {v}"))),
    }
    if out.legacy.is_empty() && out.samples.is_empty() && out.presets.is_empty() && out.patterns.is_empty() {
        let why = out.warnings.first().map(|w| format!(" ({w})")).unwrap_or_default();
        return Err(PsdError::invalid(format!("the brush file holds no readable brushes{why}")));
    }
    Ok(out)
}

// ------------------------------------------------------------------ writing

/// A length for one of the format's 32-bit fields.
fn len32(n: usize, what: &'static str) -> Result<u32> {
    u32::try_from(n).map_err(|_| PsdError::LimitExceeded(what))
}

fn write_sample_body(o: &mut Vec<u8>, s: &AbrSample, rle: bool) -> Result<()> {
    if s.width == 0 || s.height == 0 || s.width > MAX_EDGE || s.height > MAX_EDGE || !matches!(s.depth, 8 | 16) {
        return Err(PsdError::LimitExceeded("brush sample size or depth"));
    }
    for v in [0, 0, s.height as i32, s.width as i32] {
        o.extend_from_slice(&v.to_be_bytes());
    }
    o.put_u16(s.depth);
    o.push(u8::from(rle));
    let layout = PlaneLayout { planes: 1, width: s.width as usize, height: s.height as usize, depth: s.depth, version: Version::Psd };
    o.extend_from_slice(&encode_planes(if rle { Compression::Rle } else { Compression::Raw }, &s.data, &layout)?);
    Ok(())
}

/// Writes a v1 or v2 file. Sampled tips are PackBits-compressed when `rle`. A v2 brush name
/// longer than [`MAX_NAME_UNITS`] (counting its terminating NUL) is cut there, which the reader
/// would do too; writing more than [`MAX_BRUSHES`] brushes fails, as the reader stops there.
pub fn write_v12(version: u16, brushes: &[LegacyBrush], rle: bool) -> Result<Vec<u8>> {
    if !matches!(version, 1 | 2) {
        return Err(PsdError::Unsupported(format!("writing brush file version {version}")));
    }
    if brushes.len() > MAX_BRUSHES {
        return Err(PsdError::LimitExceeded("too many brushes for an .abr file"));
    }
    let mut o = Vec::new();
    o.put_u16(version);
    o.put_u16(u16::try_from(brushes.len()).map_err(|_| PsdError::LimitExceeded("too many brushes for an .abr file"))?);
    for b in brushes {
        let mut body = Vec::new();
        body.put_u32(0);
        body.put_u16(b.spacing);
        let ty = match &b.tip {
            LegacyTip::Computed { diameter, hardness, angle, roundness } => {
                for v in [*diameter, *roundness, *angle as u16, *hardness] {
                    body.put_u16(v);
                }
                1
            }
            LegacyTip::Sampled(s) => {
                if version == 2 {
                    let mut units = utf16_units(&b.name, MAX_NAME_UNITS - 1);
                    units.push(0);
                    body.put_u32(len32(units.len(), "brush name length")?);
                    for u in units {
                        body.put_u16(u);
                    }
                }
                body.push(u8::from(b.anti_alias));
                for v in [0u16, 0, s.height.min(0xffff) as u16, s.width.min(0xffff) as u16] {
                    body.put_u16(v);
                }
                write_sample_body(&mut body, s, rle)?;
                2
            }
        };
        o.put_u16(ty);
        o.put_u32(len32(body.len(), "brush too large for an .abr file")?);
        o.extend_from_slice(&body);
    }
    Ok(o)
}

fn section(o: &mut Vec<u8>, key: &[u8; 4], data: &[u8]) -> Result<()> {
    o.extend_from_slice(b"8BIM");
    o.extend_from_slice(key);
    let pad = (4 - data.len() % 4) % 4;
    o.put_u32(len32(data.len().saturating_add(pad), "brush file section too large")?);
    o.extend_from_slice(data);
    o.extend(std::iter::repeat_n(0u8, pad));
    Ok(())
}

/// Writes a v6 (`subversion` 1 or 2) file: sampled tips, embedded patterns and the preset
/// descriptors (each a `brushPreset` object), listed under `Brsh`. Every preset is at the top
/// level ([`write_v6_folders`] keeps folders).
pub fn write_v6(subversion: u16, samples: &[AbrSample], patterns: &[PsdPattern], presets: &[Descriptor], rle: bool) -> Result<Vec<u8>> {
    write_v6_folders(subversion, samples, patterns, presets, &[], rle)
}

/// A stable uuid-shaped folder id (`zuid`) derived from the folder's path and position.
fn folder_uuid(path: &[String], seq: usize) -> String {
    // FNV-1a over the path, with two seeds, for 128 bits.
    let hash = |seed: u64| {
        let mut h = 0xcbf2_9ce4_8422_2325u64 ^ seed;
        for b in path.iter().flat_map(|s| s.bytes().chain(std::iter::once(0))).chain(seq.to_le_bytes()) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    };
    let (a, b) = (hash(1), hash(2));
    format!("{:08x}-{:04x}-{:04x}-{:04x}-{:012x}", a >> 32, (a >> 16) & 0xffff, a & 0xffff, b >> 48, b & 0xffff_ffff_ffff)
}

/// The `phry` descriptor for presets in `folders` (one path per preset, in preset order). Names go
/// through [`folder_name`], as on reading, and a path deeper than [`MAX_FOLDER_DEPTH`] is an error
/// (the reader would merge its deeper folders into their ancestor).
/// Presets of one folder that are not adjacent reopen it (a reader merges them by path).
fn hierarchy_descriptor(folders: &[Vec<String>]) -> Result<Descriptor> {
    let text = |s: &str| Value::Text(crate::descriptor::UnicodeString::new_nul(s));
    let mut items = Vec::new();
    let mut open: Vec<String> = Vec::new();
    let mut seq = 0usize;
    for path in folders {
        if path.len() > MAX_FOLDER_DEPTH {
            return Err(PsdError::LimitExceeded("brush folder nested deeper than MAX_FOLDER_DEPTH"));
        }
        let path: Vec<String> = path.iter().map(|n| folder_name(n)).collect();
        let common = open.iter().zip(&path).take_while(|(a, b)| a == b).count();
        while open.len() > common {
            open.pop();
            items.push(Value::Descriptor(Descriptor::new("groupEnd")));
        }
        for name in path.iter().skip(common) {
            open.push(name.clone());
            seq += 1;
            items.push(Value::Descriptor(Descriptor::new("Grup").with("Nm  ", text(name)).with("zuid", text(&folder_uuid(&open, seq)))));
        }
        items.push(Value::Descriptor(Descriptor::new("preset")));
    }
    for _ in open {
        items.push(Value::Descriptor(Descriptor::new("groupEnd")));
    }
    Ok(Descriptor::new("null").with("hierarchy", Value::List(items)))
}

/// [`write_v6`] that also writes the preset hierarchy (`phry`): `folders` holds each preset's
/// folder path (outermost first; empty = top level), parallel to `presets`. With no folders (an
/// empty slice, or only empty paths) no hierarchy is written. Sample ids longer than 255 bytes
/// and folder paths deeper than [`MAX_FOLDER_DEPTH`] are errors; folder names are trimmed, cut
/// at 255 characters and an empty one becomes `Group`, as the reader keeps them.
pub fn write_v6_folders(
    subversion: u16,
    samples: &[AbrSample],
    patterns: &[PsdPattern],
    presets: &[Descriptor],
    folders: &[Vec<String>],
    rle: bool,
) -> Result<Vec<u8>> {
    if !folders.is_empty() && folders.len() != presets.len() {
        return Err(PsdError::invalid(format!("{} folder paths for {} brush presets", folders.len(), presets.len())));
    }
    if !matches!(subversion, 1 | 2) {
        return Err(PsdError::Unsupported(format!("brush file subversion {subversion}")));
    }
    let mut o = Vec::new();
    o.put_u16(6);
    o.put_u16(subversion);
    let mut samp = Vec::new();
    for s in samples {
        let mut e = Vec::new();
        // A cut id would no longer match the `sampledData` of the presets that cite it.
        let id = u8::try_from(s.id.len()).map_err(|_| PsdError::LimitExceeded("brush sample id longer than 255 bytes"))?;
        e.push(id);
        e.extend_from_slice(s.id.as_bytes());
        e.extend(std::iter::repeat_n(0u8, samp_header_len(subversion)));
        write_sample_body(&mut e, s, rle)?;
        samp.put_u32(len32(e.len(), "brush sample too large")?);
        let pad = (4 - e.len() % 4) % 4;
        samp.extend_from_slice(&e);
        samp.extend(std::iter::repeat_n(0u8, pad));
    }
    section(&mut o, b"samp", &samp)?;
    if !patterns.is_empty() {
        section(&mut o, b"patt", &write_pattern_block(patterns)?)?;
    }
    let list = Value::List(presets.iter().cloned().map(Value::Descriptor).collect());
    let desc = VersionedDescriptor::new(Descriptor::new("null").with("Brsh", list));
    desc.descriptor.check()?;
    section(&mut o, b"desc", &desc.to_bytes())?;
    if folders.iter().any(|f| !f.is_empty()) {
        section(&mut o, b"phry", &VersionedDescriptor::new(hierarchy_descriptor(folders)?).to_bytes())?;
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::UnicodeString;

    fn sample(id: &str, w: u32, h: u32, depth: u16) -> AbrSample {
        let bpp = usize::from(depth / 8);
        let data = (0..w as usize * h as usize * bpp).map(|i| if (i / bpp) % 3 == 0 { 255 } else { (i % 7) as u8 * 30 }).collect();
        AbrSample { id: id.into(), width: w, height: h, depth, data }
    }

    #[test]
    fn embedded_patterns_spend_the_samples_budget() {
        let p = PsdPattern {
            mode: 3,
            width: 5,
            height: 3,
            name: "p".into(),
            id: "id".into(),
            palette: None,
            depth: 8,
            channels: vec![vec![1; 15], vec![2; 15], vec![3; 15]],
            alpha: None,
        };
        let abr = write_v6(2, &[sample("s", 10, 10, 8)], &[p.clone(), p], &[], true).unwrap();
        let parse_within = |left: usize| {
            let mut out = AbrFile::default();
            let mut budget = Budget(left);
            parse_v6_within(&mut Reader::new(&abr[2..]), &mut out, &mut budget).unwrap();
            (out, budget.0)
        };
        // 100 sample bytes plus two 45-byte patterns.
        let (out, left) = parse_within(190);
        assert_eq!((out.samples.len(), out.patterns.len(), left), (1, 2, 0));
        // One byte short: the patterns no longer fit after the sample (they used not to count).
        let (out, left) = parse_within(189);
        assert_eq!((out.samples.len(), out.patterns.len(), left), (1, 0, 89));
        assert!(out.warnings.iter().any(|w| w.contains("embedded patterns unreadable")), "{:?}", out.warnings);
    }

    #[test]
    fn v1_v2_round_trip_raw_and_rle() {
        for version in [1u16, 2] {
            for rle in [false, true] {
                let brushes = vec![
                    LegacyBrush {
                        name: String::new(),
                        spacing: 25,
                        anti_alias: true,
                        tip: LegacyTip::Computed { diameter: 19, hardness: 80, angle: -30, roundness: 50 },
                    },
                    LegacyBrush {
                        name: if version == 2 { "Leaf ✓".into() } else { String::new() },
                        spacing: 40,
                        anti_alias: false,
                        tip: LegacyTip::Sampled(sample("", 13, 9, 8)),
                    },
                    LegacyBrush { name: String::new(), spacing: 10, anti_alias: true, tip: LegacyTip::Sampled(sample("", 4, 6, 16)) },
                ];
                let bytes = write_v12(version, &brushes, rle).unwrap();
                let f = parse(&bytes).unwrap();
                assert_eq!(f.version, version);
                assert_eq!(f.legacy, brushes, "v{version} rle={rle}");
                assert!(f.warnings.is_empty(), "{:?}", f.warnings);
            }
        }
    }

    #[test]
    fn v6_round_trip_both_subversions() {
        let samples = vec![sample("$abc", 20, 11, 8), sample("$def", 5, 5, 16)];
        let preset = Descriptor::new("brushPreset")
            .with("Nm  ", Value::Text(UnicodeString::new_nul("Grass")))
            .with("Brsh", Value::Descriptor(Descriptor::new("sampledBrush").with("sampledData", Value::Text(UnicodeString::new_nul("$abc")))));
        for sub in [1u16, 2] {
            for rle in [false, true] {
                let bytes = write_v6(sub, &samples, &[], std::slice::from_ref(&preset), rle).unwrap();
                let f = parse(&bytes).unwrap();
                assert_eq!((f.version, f.subversion), (6, sub));
                assert_eq!(f.samples, samples);
                assert_eq!(f.presets, vec![preset.clone()]);
                assert!(f.warnings.is_empty(), "{:?}", f.warnings);
            }
        }
        assert_eq!(samples[1].to_unit().len(), 25);
    }

    #[test]
    fn hostile_input_errors_without_panicking() {
        assert!(parse(&[]).is_err());
        assert!(parse(&[0, 3, 0, 0]).is_err());
        assert!(parse(&[0, 6, 0, 9]).is_err());
        // Absurd sample bounds.
        let mut s = sample("", 2, 2, 8);
        s.width = MAX_EDGE + 1;
        assert!(write_v12(1, &[LegacyBrush { name: String::new(), spacing: 1, anti_alias: true, tip: LegacyTip::Sampled(s) }], false).is_err());
        let good = write_v6(2, &[sample("$a", 30, 30, 8)], &[], &[Descriptor::new("brushPreset")], true).unwrap();
        for cut in 0..good.len() {
            let _ = parse(&good[..cut]);
        }
        let v2 = write_v12(2, &[LegacyBrush { name: "x".into(), spacing: 1, anti_alias: true, tip: LegacyTip::Sampled(sample("", 9, 9, 16)) }], true)
            .unwrap();
        for cut in 0..v2.len() {
            let _ = parse(&v2[..cut]);
        }
        // Flip every byte once: never panics.
        for i in 0..good.len() {
            let mut b = good.clone();
            b[i] ^= 0xa5;
            let _ = parse(&b);
        }
        // A huge declared count with no data is an error, not an allocation.
        assert!(parse(&[0, 2, 0xff, 0xff]).is_err());
    }

    fn named(n: &str) -> Descriptor {
        Descriptor::new("brushPreset").with("Nm  ", Value::Text(UnicodeString::new_nul(n)))
    }

    /// Hierarchy tokens: `G(name)` opens, `P` is a preset, `E` closes.
    enum Tok<'a> {
        G(&'a str),
        P,
        E,
        /// A token of a class the reader does not know.
        U,
    }

    /// A v6 file with `n` presets and a hand-made `phry` token stream.
    fn with_phry(n: usize, toks: &[Tok]) -> Vec<u8> {
        let presets: Vec<Descriptor> = (0..n).map(|i| named(&format!("B{i}"))).collect();
        let mut bytes = write_v6(2, &[], &[], &presets, false).unwrap();
        section(&mut bytes, b"phry", &phry_bytes(toks)).unwrap();
        bytes
    }

    /// A `phry` section body holding `toks`.
    fn phry_bytes(toks: &[Tok]) -> Vec<u8> {
        let items = toks
            .iter()
            .map(|t| {
                Value::Descriptor(match t {
                    Tok::G(name) => Descriptor::new("Grup")
                        .with("Nm  ", Value::Text(UnicodeString::new_nul(name)))
                        .with("zuid", Value::Text(UnicodeString::new_nul("c9ee8fd5-eb7d-924c-9e95-ddc98e40bb6c"))),
                    Tok::P => Descriptor::new("preset"),
                    Tok::E => Descriptor::new("groupEnd"),
                    Tok::U => Descriptor::new("bogus"),
                })
            })
            .collect();
        VersionedDescriptor::new(Descriptor::new("null").with("hierarchy", Value::List(items))).to_bytes()
    }

    fn path(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn phry_flat_folders_like_photoshop_25() {
        // The layout of Photoshop 25.1's default brushes: four folders, every preset in one.
        use Tok::*;
        let f = parse(&with_phry(5, &[G("General"), P, P, E, G("Dry Media"), P, E, G("Wet Media"), P, E, G("Special Effects"), P, E])).unwrap();
        assert_eq!(f.folders, vec![path(&["General"]), path(&["General"]), path(&["Dry Media"]), path(&["Wet Media"]), path(&["Special Effects"])]);
        assert!(f.warnings.is_empty(), "{:?}", f.warnings);
    }

    #[test]
    fn phry_nested_folders_and_top_level_presets() {
        use Tok::*;
        let f = parse(&with_phry(5, &[P, G("Animals"), G("Birds"), P, E, P, G("Fish"), P, E, E, P])).unwrap();
        assert_eq!(f.folders, vec![path(&[]), path(&["Animals", "Birds"]), path(&["Animals"]), path(&["Animals", "Fish"]), path(&[])]);
        assert!(f.warnings.is_empty(), "{:?}", f.warnings);
        // No folder at all: no hierarchy.
        let f = parse(&with_phry(2, &[P, P])).unwrap();
        assert!(f.folders.is_empty());
    }

    #[test]
    fn phry_mismatches_become_warnings() {
        use Tok::*;
        // A stray groupEnd is ignored; an unclosed folder still holds its presets.
        let f = parse(&with_phry(2, &[E, G("A"), P, E, E, G("B"), P])).unwrap();
        assert_eq!(f.folders, vec![path(&["A"]), path(&["B"])]);
        assert!(f.warnings.iter().any(|w| w.contains("folder end")), "{:?}", f.warnings);
        // Fewer preset tokens than presets: the rest are at the top level.
        let f = parse(&with_phry(3, &[G("A"), P, E])).unwrap();
        assert_eq!(f.folders, vec![path(&["A"]), path(&[]), path(&[])]);
        assert!(f.warnings.iter().any(|w| w.contains("list 1 brushes but the file holds 3")), "{:?}", f.warnings);
        // More preset tokens than presets: extras ignored.
        let f = parse(&with_phry(1, &[G("A"), P, P, P, E])).unwrap();
        assert_eq!(f.folders, vec![path(&["A"])]);
        assert_eq!(f.presets.len(), 1);
        assert!(!f.warnings.is_empty());
        // A depth bomb: folders deeper than the limit merge into their ancestor at the limit.
        let mut toks: Vec<Tok> = (0..10_000).map(|_| G("deep")).collect();
        toks.push(P);
        toks.extend((0..10_000).map(|_| E));
        toks.extend([G("next"), P, E]);
        let f = parse(&with_phry(2, &toks)).unwrap();
        assert_eq!(f.folders[0].len(), MAX_FOLDER_DEPTH);
        assert_eq!(f.folders[1], path(&["next"]));
        assert!(f.warnings.iter().any(|w| w.contains("deeper")), "{:?}", f.warnings);
        // An unreadable hierarchy: imported flat, with a warning.
        let mut bytes = write_v6(2, &[], &[], &[named("x")], false).unwrap();
        section(&mut bytes, b"phry", &[0, 0, 0, 16, 0xff, 0xff]).unwrap();
        let f = parse(&bytes).unwrap();
        assert!(f.folders.is_empty() && f.presets.len() == 1);
        assert!(f.warnings.iter().any(|w| w.contains("phry")), "{:?}", f.warnings);
        // Truncations and bit flips of a file with a hierarchy never panic.
        let good = with_phry(3, &[G("A"), P, G("B"), P, E, E, P]);
        for cut in 0..good.len() {
            let _ = parse(&good[..cut]);
        }
        for i in 0..good.len() {
            let mut b = good.clone();
            b[i] ^= 0x5a;
            let _ = parse(&b);
        }
    }

    #[test]
    fn phry_builds_paths_only_for_the_files_presets() {
        use Tok::*;
        // A few-KB section listing 100,000 deep presets for a file with 2: two paths are built.
        let mut toks: Vec<Tok> = (0..MAX_FOLDER_DEPTH).map(|_| G("folder")).collect();
        toks.extend((0..100_000).map(|_| P));
        let mut warnings = Vec::new();
        let folders = read_phry(&phry_bytes(&toks), 2, &mut warnings).unwrap();
        assert_eq!(folders.len(), 2);
        assert_eq!(folders.capacity(), 2);
        assert_eq!(folders[1].len(), MAX_FOLDER_DEPTH);
        assert!(warnings.iter().any(|w| w.contains("list 100000 brushes but the file holds 2")), "{warnings:?}");
        // `phry` before `desc` still pairs with the file's presets.
        let mut bytes = write_v6(2, &[], &[], &[named("a"), named("b")], false).unwrap();
        let at = bytes.windows(8).position(|w| w == b"8BIMdesc").unwrap();
        let mut phry = Vec::new();
        section(&mut phry, b"phry", &phry_bytes(&[G("A"), P, E, P])).unwrap();
        bytes.splice(at..at, phry);
        let f = parse(&bytes).unwrap();
        assert_eq!(f.folders, vec![path(&["A"]), path(&[])]);
        assert!(f.warnings.is_empty(), "{:?}", f.warnings);
    }

    #[test]
    fn phry_folder_paths_stay_within_their_byte_budget() {
        use Tok::*;
        // Thousands of presets under 32 folders of 255-character names would need ~27 MB of paths.
        let long = "x".repeat(MAX_FOLDER_NAME);
        let mut toks: Vec<Tok> = (0..MAX_FOLDER_DEPTH).map(|_| G(&long)).collect();
        toks.extend((0..3_000).map(|_| P));
        let mut warnings = Vec::new();
        let folders = read_phry(&phry_bytes(&toks), 3_000, &mut warnings).unwrap();
        assert_eq!(folders.len(), 3_000);
        let held: usize = folders.iter().flatten().map(|n| n.len() + size_of::<String>()).sum();
        assert!(held <= MAX_FOLDER_BYTES, "{held}");
        assert_eq!(folders[0].len(), MAX_FOLDER_DEPTH);
        assert!(folders[2_999].is_empty(), "past the budget: top level");
        assert!(warnings.iter().any(|w| w.contains("too large")), "{warnings:?}");
    }

    #[test]
    fn phry_round_trips_through_the_writer() {
        let presets: Vec<Descriptor> = (0..6).map(|i| named(&format!("B{i}"))).collect();
        let folders = vec![path(&[]), path(&["Set", "Ink"]), path(&["Set", "Ink"]), path(&["Set"]), path(&["Other"]), path(&["Set", "Ink"])];
        let bytes = write_v6_folders(2, &[], &[], &presets, &folders, true).unwrap();
        let f = parse(&bytes).unwrap();
        assert_eq!(f.presets, presets);
        assert_eq!(f.folders, folders);
        assert!(f.warnings.is_empty(), "{:?}", f.warnings);
        // No folders: no phry section, same bytes as write_v6.
        assert_eq!(write_v6_folders(2, &[], &[], &presets, &vec![Vec::new(); 6], true).unwrap(), write_v6(2, &[], &[], &presets, true).unwrap());
        // Mismatched lengths are an error.
        assert!(write_v6_folders(2, &[], &[], &presets, &folders[..2], true).is_err());
    }

    // ---- limits, budget and the reader/writer boundary (review pass dd71, batch U)

    /// A sample body (bounds, depth, compression, data) of `w` x `h`.
    fn sample_body_bytes(w: i32, h: i32, depth: u16, comp: u8, data: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        for v in [0, 0, h, w] {
            b.put_i32(v);
        }
        b.put_u16(depth);
        b.push(comp);
        b.extend_from_slice(data);
        b
    }

    /// A v1/v2 sampled-brush entry; `name` is the v2 name's units (count included).
    fn legacy_sampled(name: Option<&[u16]>, sample_body: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        body.put_u32(0);
        body.put_u16(1);
        if let Some(units) = name {
            body.put_u32(units.len() as u32);
            for &u in units {
                body.put_u16(u);
            }
        }
        body.push(1);
        body.extend_from_slice(&[0; 8]);
        body.extend_from_slice(sample_body);
        let mut e = Vec::new();
        e.put_u16(2);
        e.put_u32(body.len() as u32);
        e.extend_from_slice(&body);
        e
    }

    fn legacy_computed() -> Vec<u8> {
        let mut e = vec![0, 1, 0, 0, 0, 14];
        e.extend_from_slice(&[0, 0, 0, 0, 0, 25, 0, 19, 0, 100, 0, 0, 0, 50]);
        e
    }

    fn legacy_file(version: u16, count: u16, entries: &[Vec<u8>]) -> Vec<u8> {
        let mut f = Vec::new();
        f.put_u16(version);
        f.put_u16(count);
        for e in entries {
            f.extend_from_slice(e);
        }
        f
    }

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn the_sample_edge_cap_is_inclusive() {
        let edge = MAX_EDGE as i32;
        for (w, h, fits) in [(edge, 1, true), (edge + 1, 1, false), (1, edge, true), (1, edge + 1, false)] {
            let data = vec![9u8; if fits { (w * h) as usize } else { 0 }];
            let bytes = sample_body_bytes(w, h, 8, 0, &data);
            let got = read_sample_body(&mut Reader::new(&bytes), String::new(), &mut Budget(MAX_TOTAL_BYTES));
            match got {
                Ok(s) => assert!(fits && (s.width as i32, s.height as i32) == (w, h), "{w}x{h}"),
                Err(e) => assert!(!fits && matches!(e, TipError::Skip(PsdError::LimitExceeded(_))), "{w}x{h}"),
            }
        }
    }

    /// A tip over the file's budget is refused before its data is allocated or decoded: here the
    /// data is missing, which a decode would report instead.
    #[test]
    fn a_tip_over_the_budget_is_refused_before_it_is_decoded() {
        let bytes = sample_body_bytes(4, 4, 8, 0, &[]);
        for (left, over) in [(15, true), (16, false), (17, false)] {
            let got = read_sample_body(&mut Reader::new(&bytes), String::new(), &mut Budget(left));
            assert_eq!(matches!(got, Err(TipError::Budget)), over, "budget {left}");
            assert!(got.is_err(), "there is no data to decode");
        }
    }

    #[test]
    fn sampled_tips_stop_at_max_brushes_over_the_whole_file() {
        let tips = |n: usize| write_v6(1, &vec![sample("", 1, 1, 8); n], &[], &[], false).unwrap();
        let f = parse(&tips(MAX_BRUSHES)).unwrap();
        assert_eq!(f.samples.len(), MAX_BRUSHES);
        assert!(f.warnings.is_empty(), "{:?}", f.warnings);
        let f = parse(&tips(MAX_BRUSHES + 1)).unwrap();
        assert_eq!(f.samples.len(), MAX_BRUSHES);
        assert!(f.warnings.iter().any(|w| w.contains("too many sampled tips")), "{:?}", f.warnings);
        // A second `samp` section continues the count; it doesn't start over.
        let mut two = tips(MAX_BRUSHES - 1);
        let more = tips(3);
        let at = more.windows(8).position(|w| w == b"8BIMsamp").unwrap();
        two.extend_from_slice(&more[at..]);
        let f = parse(&two).unwrap();
        assert_eq!(f.samples.len(), MAX_BRUSHES);
        assert!(f.warnings.iter().any(|w| w.contains("too many sampled tips")), "{:?}", f.warnings);
    }

    #[test]
    fn legacy_brushes_stop_at_max_brushes() {
        let entries = vec![legacy_computed(); MAX_BRUSHES + 1];
        let f = parse(&legacy_file(1, MAX_BRUSHES as u16, &entries[..MAX_BRUSHES])).unwrap();
        assert_eq!(f.legacy.len(), MAX_BRUSHES);
        assert!(f.warnings.is_empty(), "{:?}", f.warnings);
        let f = parse(&legacy_file(1, (MAX_BRUSHES + 1) as u16, &entries)).unwrap();
        assert_eq!(f.legacy.len(), MAX_BRUSHES);
        assert!(f.warnings.iter().any(|w| w.contains("too many brushes")), "{:?}", f.warnings);
        // The writer stops where the reader does.
        let brush = LegacyBrush {
            name: String::new(),
            spacing: 1,
            anti_alias: true,
            tip: LegacyTip::Computed { diameter: 5, hardness: 5, angle: 0, roundness: 5 },
        };
        assert!(write_v12(1, &vec![brush.clone(); MAX_BRUSHES], false).is_ok());
        assert!(write_v12(1, &vec![brush; MAX_BRUSHES + 1], false).is_err());
    }

    #[test]
    fn presets_stop_at_max_brushes_over_every_desc_section() {
        let presets = |n: usize| (0..n).map(|_| Descriptor::new("brushPreset")).collect::<Vec<_>>();
        let f = parse(&write_v6(2, &[], &[], &presets(MAX_BRUSHES), false).unwrap()).unwrap();
        assert_eq!(f.presets.len(), MAX_BRUSHES);
        assert!(f.warnings.is_empty(), "{:?}", f.warnings);
        // 12,000 + 12,000 in two sections: the second adds 8,000 and says 4,000 were skipped.
        let mut bytes = write_v6(2, &[], &[], &presets(12_000), false).unwrap();
        let list = Value::List(presets(12_000).into_iter().map(Value::Descriptor).collect());
        let desc = VersionedDescriptor::new(Descriptor::new("null").with("Brsh", list));
        section(&mut bytes, b"desc", &desc.to_bytes()).unwrap();
        let f = parse(&bytes).unwrap();
        assert_eq!(f.presets.len(), MAX_BRUSHES);
        assert!(f.warnings.iter().any(|w| w.contains("4000 past")), "{:?}", f.warnings);
        // Entries that are not presets are counted, not lost without a word.
        let list = Value::List(vec![Value::Descriptor(Descriptor::new("brushPreset")), Value::Text(UnicodeString::new_nul("x"))]);
        let mut bytes = write_v6(2, &[sample("", 1, 1, 8)], &[], &[], false).unwrap();
        let desc = VersionedDescriptor::new(Descriptor::new("null").with("Brsh", list));
        section(&mut bytes, b"desc", &desc.to_bytes()).unwrap();
        let f = parse(&bytes).unwrap();
        assert_eq!(f.presets.len(), 1);
        assert!(f.warnings.iter().any(|w| w.contains("1 entries that are not brush presets")), "{:?}", f.warnings);
    }

    /// Four 100-byte raw tips and a computed brush.
    fn four_tips_file() -> Vec<u8> {
        let tip = legacy_sampled(None, &sample_body_bytes(10, 10, 8, 0, &[5; 100]));
        legacy_file(1, 4, &[legacy_computed(), tip.clone(), tip.clone(), tip])
    }

    #[test]
    fn spending_the_file_budget_stops_the_parse_but_other_limits_only_skip_a_brush() {
        let bytes = four_tips_file();
        let parse_with = |budget: usize| {
            let mut out = AbrFile::default();
            let r = parse_v12_within(&mut Reader::new(&bytes[2..]), 1, &mut out, &mut Budget(budget));
            (r, out)
        };
        // 300 bytes hold the three tips; 299 doesn't hold the third, and that ends the parse.
        let (r, out) = parse_with(300);
        assert!(r.is_ok() && out.legacy.len() == 4, "{:?}", out.warnings);
        let (r, _) = parse_with(299);
        assert!(matches!(r, Err(PsdError::LimitExceeded(_))), "{r:?}");
        // The `samp` route ends the parse the same way.
        let v6 = write_v6(1, &vec![sample("", 10, 10, 8); 3], &[], &[], false).unwrap();
        let parse_v6_with = |budget: usize| parse_v6_within(&mut Reader::new(&v6[2..]), &mut AbrFile::default(), &mut Budget(budget));
        assert!(parse_v6_with(300).is_ok());
        assert!(matches!(parse_v6_with(299), Err(PsdError::LimitExceeded(_))));
        // A tip over MAX_EDGE is a skipped brush: the parse goes on with the rest.
        let wide = legacy_sampled(None, &sample_body_bytes(MAX_EDGE as i32 + 1, 1, 8, 0, &[]));
        let f = parse(&legacy_file(1, 2, &[wide, legacy_computed()])).unwrap();
        assert_eq!(f.legacy.len(), 1);
        assert!(f.warnings.iter().any(|w| w.contains("brush 1") && w.contains("skipped")), "{:?}", f.warnings);
    }

    #[test]
    fn damaged_tips_do_not_spend_the_file_budget() {
        // Five tips that claim 8192 x 8192 at 16 bits (128 MiB each, 640 MiB in all) but carry no
        // pixels, then a good brush: all five are skipped and the budget is still whole.
        let big = legacy_sampled(None, &sample_body_bytes(MAX_EDGE as i32, MAX_EDGE as i32, 16, 0, &[]));
        let mut entries = vec![big; 5];
        entries.push(legacy_computed());
        let f = parse(&legacy_file(1, 6, &entries)).unwrap();
        assert_eq!(f.legacy.len(), 1);
        assert_eq!(f.warnings.len(), 5, "{:?}", f.warnings);
    }

    #[test]
    fn a_v2_name_is_cut_at_the_cap_not_refused() {
        let sampled = sample_body_bytes(1, 1, 8, 0, &[7]);
        let parse_name = |name: &[u16]| parse(&legacy_file(2, 1, &[legacy_sampled(Some(name), &sampled)])).unwrap();
        let a = |n: usize, nul: bool| {
            let mut u = vec![u16::from(b'a'); n];
            if nul {
                u.push(0);
            }
            u
        };
        // The literal 4096 is the contract (a test written in terms of MAX_NAME_UNITS would follow it).
        // The cap counts the terminating NUL: 4,095 letters and the NUL fit, and so do 4,096
        // letters when the NUL is what is dropped.
        for (letters, kept, cut) in [(4095, 4095, false), (4096, 4096, false), (4097, 4096, true)] {
            let f = parse_name(&a(letters, true));
            assert_eq!(f.legacy.len(), 1, "{letters} letters: the brush stays");
            assert_eq!(f.legacy[0].name.len(), kept, "{letters} letters");
            assert_eq!(f.warnings.iter().any(|w| w.contains("was cut")), cut, "{letters} letters: {:?}", f.warnings);
        }
        // A cut inside a surrogate pair drops the pair's first half too.
        let mut u = a(4095, false);
        u.extend(units("\u{1F600}x"));
        assert_eq!(parse_name(&u).legacy[0].name, "a".repeat(4095));
        // What the writer writes the reader reads: a longer name comes back cut to the cap.
        let brush = |name: String| LegacyBrush { name, spacing: 1, anti_alias: true, tip: LegacyTip::Sampled(sample("", 2, 2, 8)) };
        let written = write_v12(2, &[brush("x".repeat(12_000))], false).unwrap();
        let f = parse(&written).unwrap();
        assert_eq!(f.legacy.len(), 1);
        assert_eq!(f.legacy[0].name.len(), 4095);
        assert!(f.warnings.is_empty(), "{:?}", f.warnings);
    }

    #[test]
    fn legacy_files_cut_short_keep_their_earlier_brushes() {
        // A header cut after the first brush (1 to 5 bytes left) used to fail the whole parse.
        for stray in 1..=5usize {
            let mut bytes = legacy_file(1, 2, &[legacy_computed()]);
            bytes.extend(std::iter::repeat_n(0u8, stray));
            let f = parse(&bytes).unwrap_or_else(|e| panic!("{stray} stray bytes: {e}"));
            assert_eq!(f.legacy.len(), 1, "{stray}");
            assert!(f.warnings.iter().any(|w| w.contains("truncated")), "{stray}: {:?}", f.warnings);
        }
        // Brushes past the declared count are said so.
        let mut bytes = legacy_file(1, 1, &[legacy_computed()]);
        bytes.extend_from_slice(&legacy_computed());
        let f = parse(&bytes).unwrap();
        assert_eq!(f.legacy.len(), 1);
        assert!(f.warnings.iter().any(|w| w.contains("were ignored")), "{:?}", f.warnings);
    }

    #[test]
    fn a_patterns_only_file_reads_back() {
        let p = PsdPattern {
            mode: 3,
            width: 5,
            height: 3,
            name: "p".into(),
            id: "id".into(),
            palette: None,
            depth: 8,
            channels: vec![vec![1; 15], vec![2; 15], vec![3; 15]],
            alpha: None,
        };
        let f = parse(&write_v6(2, &[], std::slice::from_ref(&p), &[], false).unwrap()).unwrap();
        assert_eq!(f.patterns, vec![p]);
    }

    #[test]
    fn short_reads_report_the_shared_readers_eof() {
        for bytes in [&[][..], &[0], &[0, 6]] {
            let got = parse(bytes);
            assert!(matches!(got, Err(PsdError::UnexpectedEof { .. })), "{bytes:?}: {got:?}");
        }
        // A section header cut short is not a read past the end: nothing readable is left.
        assert!(parse(&[0, 6, 0, 1, b'8', b'B']).is_err());
    }

    #[test]
    fn the_writers_refuse_what_the_reader_would_change() {
        let id = |n: usize| AbrSample { id: "i".repeat(n), ..sample("", 2, 2, 8) };
        assert!(write_v6(2, &[id(255)], &[], &[], false).is_ok());
        assert!(write_v6(2, &[id(256)], &[], &[], false).is_err(), "an id is never cut");
        let presets = [named("a")];
        let deep = |n: usize| vec![vec!["f".to_string(); n]];
        let f = parse(&write_v6_folders(2, &[], &[], &presets, &deep(MAX_FOLDER_DEPTH), false).unwrap()).unwrap();
        assert_eq!(f.folders[0].len(), MAX_FOLDER_DEPTH);
        assert!(write_v6_folders(2, &[], &[], &presets, &deep(MAX_FOLDER_DEPTH + 1), false).is_err());
        // Folder names are kept the way the reader keeps them: trimmed, never empty.
        let presets = [named("a"), named("b"), named("c")];
        let folders = vec![vec!["  Set ".to_string()], vec![String::new()], vec!["x".repeat(MAX_FOLDER_NAME + 10)]];
        let f = parse(&write_v6_folders(2, &[], &[], &presets, &folders, false).unwrap()).unwrap();
        assert_eq!(f.folders, vec![path(&["Set"]), path(&["Group"]), vec!["x".repeat(MAX_FOLDER_NAME)]]);
        assert_eq!(folder_name(&folder_name("  y ")), "y");
    }

    #[test]
    fn unknown_hierarchy_entries_and_a_second_phry_are_reported() {
        use Tok::*;
        let f = parse(&with_phry(1, &[G("A"), P, U, E])).unwrap();
        assert_eq!(f.folders, vec![path(&["A"])]);
        assert!(f.warnings.iter().any(|w| w.contains("1 entries that are not folders or brushes")), "{:?}", f.warnings);
        let mut bytes = with_phry(1, &[G("A"), P, E]);
        section(&mut bytes, b"phry", &phry_bytes(&[G("B"), P, E])).unwrap();
        let f = parse(&bytes).unwrap();
        assert_eq!(f.folders, vec![path(&["B"])]);
        assert!(f.warnings.iter().any(|w| w.contains("second brush folder section")), "{:?}", f.warnings);
    }

    #[test]
    fn a_zero_length_samp_entry_ends_the_section_and_says_so_when_data_follows() {
        let mut entry = vec![0u8];
        entry.extend_from_slice(&[0; 10]);
        entry.extend_from_slice(&sample_body_bytes(1, 1, 8, 0, &[7]));
        let mut samp = Vec::new();
        samp.put_u32(entry.len() as u32);
        samp.extend_from_slice(&entry);
        samp.push(0); // pad to 4
        let read = |tail: &[u8]| {
            let mut data = samp.clone();
            data.extend_from_slice(tail);
            let mut out = AbrFile::default();
            read_samp(&data, 1, &mut out, &mut Budget(MAX_TOTAL_BYTES), &mut 0).unwrap();
            out
        };
        let quiet = read(&[0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(quiet.samples.len(), 1);
        assert!(quiet.warnings.is_empty(), "{:?}", quiet.warnings);
        let loud = read(&[0, 0, 0, 0, 0, 0, 0, 9]);
        assert_eq!(loud.samples.len(), 1);
        assert!(loud.warnings.iter().any(|w| w.contains("zero-length")), "{:?}", loud.warnings);
    }
}
