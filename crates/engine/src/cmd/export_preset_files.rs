//! Export preset files: our own `.lcexport` JSON (import and export), Lightroom Classic export
//! presets (`.lrtemplate`, a Lua table with `type = "export"` whose `value` holds the Export
//! dialog's settings as `LR_*` / `export_*` keys), and `.zip` bundles of these.
//!
//! Read from the formats' public structure (Lua's table syntax) and black-box observation of files
//! the person exported; no other program's code. Settings with no counterpart here are reported by
//! name (every key of the preset nothing read, bar those of formats and switches the preset doesn't
//! use), never a reason to refuse the file.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::metadata_files::{FreeNames, ext_of, stem_of};
use super::{CommandSpec, always, bad, cmd, str_param};
use crate::export::{ExportOptions, ExportPreset, LIMIT_KB_RANGE, OutputSpace, PPI_RANGE, START_NUMBER_RANGE, builtin_presets, subfolder_problem};
use crate::preset_import::{Lua, delocalize, parse_lua};
use crate::presets::FolderWalk;
use crate::{Result, Session};

/// File extension of exported export presets (JSON).
pub const EXPORT_PRESET_EXT: &str = "lcexport";
/// `format` tag of an exported export-preset file.
const FILE_FORMAT: &str = "photo.exportPresets";
/// More presets than this in one file are not read.
/// Most export presets one file, and one import (all its files and zip entries together), adds.
pub const MAX_PRESETS: usize = 10_000;

#[derive(Serialize, Deserialize)]
struct PresetFile {
    format: String,
    version: u32,
    presets: Vec<ExportPreset>,
}

/// An export preset read from a file; the settings it couldn't keep are `preset.unmapped`.
#[derive(Clone, Debug)]
pub struct Found {
    pub preset: ExportPreset,
    pub file: String,
}

/// Most skipped presets or entries one file's report lists by name; the rest are counted in one line.
pub const MAX_SKIPPED_LISTED: usize = 100;

/// The presets and zip entries a file held that were left out, each with its reason (FX-221): the
/// import reports them in `failed`, so a file whose presets were all refused does not look like
/// one that had nothing in it.
#[derive(Clone, Debug, Default)]
pub struct Skipped {
    /// `(file or zip entry, reason)`, at most [`MAX_SKIPPED_LISTED`].
    pub listed: Vec<(String, String)>,
    /// Those past the limit, not listed.
    pub more: usize,
}

impl Skipped {
    fn add(&mut self, what: String, why: String) {
        if self.listed.len() < MAX_SKIPPED_LISTED {
            self.listed.push((what, why));
        } else {
            self.more += 1;
        }
    }

    fn append(&mut self, other: Skipped) {
        self.more += other.more;
        for (what, why) in other.listed {
            self.add(what, why);
        }
    }

    fn is_empty(&self) -> bool {
        self.listed.is_empty() && self.more == 0
    }

    /// The `failed` rows `[file or entry, reason]`; `file` is named on the line that counts the rest.
    fn rows(self, file: &str) -> Vec<Value> {
        let more = (self.more > 0).then(|| json!([file, format!("and {} more export presets or entries were skipped (not listed)", self.more)]));
        self.listed.into_iter().map(|(what, why)| json!([what, why])).chain(more).collect()
    }
}

/// What reading one file gave: the export presets in it and what it held that was left out.
#[derive(Clone, Debug, Default)]
pub struct Parsed {
    pub found: Vec<Found>,
    pub skipped: Skipped,
}

/// A Lightroom file-naming template (`{{image_name}}-{{naming_sequenceNumber_3Digits}}`) as ours
/// (`{name}-{seq:3}`), with the tokens we have no counterpart for (left out).
pub fn lr_naming(tokens: &str) -> (String, Vec<String>) {
    let mut out = String::new();
    let mut unknown = Vec::new();
    let mut rest = tokens;
    while let Some(i) = rest.find("{{") {
        out.push_str(rest.get(..i).unwrap_or_default());
        let after = rest.get(i + 2..).unwrap_or_default();
        let Some(j) = after.find("}}") else {
            out.push_str(rest.get(i..).unwrap_or_default());
            rest = "";
            break;
        };
        let tok = after.get(..j).unwrap_or_default().trim();
        rest = after.get(j + 2..).unwrap_or_default();
        let t = tok.strip_prefix("com.adobe.").unwrap_or(tok);
        let lower = t.to_ascii_lowercase();
        // the digit count of a sequence number: `naming_sequenceNumber_3Digits`. Lightroom's Image # and Total # are
        // `naming_operationSequence_*` and `naming_sequenceTotal_*`: no counterpart, so they are reported as unknown
        let digits = |s: &str| -> Option<usize> {
            let n = s.rsplit('_').next()?.trim_end_matches("digits").trim_end_matches("digit");
            n.parse::<usize>().ok().filter(|n| (1..=9).contains(n))
        };
        // Lightroom spells month `MM` and minutes `mm`: these are case-sensitive
        let exact = match t {
            "date_MM" => Some("{date:%m}"),
            "date_mm" => Some("{date:%M}"),
            "date_ss" => Some("{date:%S}"),
            "date_hh" | "date_HH" => Some("{date:%H}"),
            _ => None,
        };
        let mapped = if let Some(e) = exact {
            Some(e.to_string())
        } else {
            match lower.as_str() {
                "image_name" | "image_filename" | "image_originalname" => Some("{name}".to_string()),
                "image_originalnumbersuffix"
                | "image_filenumbersuffix"
                | "image_filename_number_suffix"
                | "image_originalname_number_suffix"
                | "image_original_number_suffix"
                | "image_file_number_suffix"
                | "number_suffix" => Some("{num}".into()),
                "custom_token" | "custom_text" | "naming_custom_token" => Some("{custom}".into()),
                "title" | "metadata_title" => Some("{title}".into()),
                "creator" | "artist" | "metadata_creator" => Some("{creator}".into()),
                "model" | "camera" | "cameramodel" | "exif_model" => Some("{camera}".into()),
                "lens" | "exif_lens" => Some("{lens}".into()),
                "isospeedrating" | "iso" | "exif_iso" => Some("{iso}".into()),
                "rating" | "isorating" => Some("{rating}".into()),
                "folder_name" | "foldername" | "image_foldername" => Some("{folder}".into()),
                "date_yyyy" | "date_year" | "date_fullyear" => Some("{date:%Y}".into()),
                "date_yy" | "date_shortyear" => Some("{date:%y}".into()),
                "date_dd" | "date_day" => Some("{date:%d}".into()),
                "date_month" | "date_fullmonth" => Some("{date:%B}".into()),
                "date_mon" | "date_shortmonth" => Some("{date:%b}".into()),
                "date_yyyymmdd" => Some("{date:%Y%m%d}".into()),
                "date_yymmdd" => Some("{date:%y%m%d}".into()),
                "date_local" | "date_iso" => Some("{date:%Y-%m-%d}".into()),
                "date_hour" => Some("{date:%H}".into()),
                "date_minute" => Some("{date:%M}".into()),
                "date_second" => Some("{date:%S}".into()),
                s if s.starts_with("naming_sequencenumber") || s.starts_with("sequencenumber") => Some(match digits(s) {
                    Some(n) => format!("{{seq:{n}}}"),
                    None => "{seq:1}".into(),
                }),
                _ => None,
            }
        };
        match mapped {
            Some(m) => out.push_str(&m),
            None => unknown.push(tok.to_string()),
        }
    }
    out.push_str(rest);
    (out, unknown)
}

/// Look up an export preset key in `v`: Lightroom Classic `.lrtemplate` files on disk store keys
/// without the `LR_` prefix (e.g. `format`, `jpeg_quality`, `size_doConstrain`, `collisionHandling`)
/// or with `export_` (`export_colorSpace`, `export_bitDepth`, `export_destinationType`), while
/// SDK / publish templates prefix them with `LR_`. Gives the key as the file spells it, too.
fn lfind<'a>(v: &'a Lua, k: &str) -> Option<(&'a str, &'a Lua)> {
    let base = k.strip_prefix("LR_").unwrap_or(k);
    let short = base.strip_prefix("export_").unwrap_or(base);
    let candidates = [
        k.to_string(),
        base.to_string(),
        format!("LR_{base}"),
        short.to_string(),
        format!("LR_{short}"),
        format!("export_{short}"),
        format!("LR_export_{short}"),
    ];
    let Lua::Table(_, m) = v else { return None };
    for c in &candidates {
        if let Some((key, found)) = m.iter().find(|(key, _)| key == c) {
            return Some((key, found));
        }
    }
    for c in &candidates {
        if let Some((key, found)) = m.iter().find(|(key, _)| key.eq_ignore_ascii_case(c)) {
            return Some((key, found));
        }
    }
    None
}

fn lget<'a>(v: &'a Lua, k: &str) -> Option<&'a Lua> {
    lfind(v, k).map(|(_, found)| found)
}

fn num_of(v: &Lua) -> Option<f64> {
    match v {
        Lua::Num(n) if n.is_finite() => Some(*n),
        Lua::Str(s) => s.trim().parse::<f64>().ok().filter(|n| n.is_finite()),
        _ => None,
    }
}

fn bool_of(v: &Lua) -> Option<bool> {
    match v {
        Lua::Bool(b) => Some(*b),
        Lua::Num(n) => Some(*n != 0.0),
        Lua::Str(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// The name two spellings of one Lightroom key share (`LR_export_colorSpace`, `export_colorSpace`,
/// `colorSpace`), lower-cased.
fn canon(key: &str) -> String {
    let k = key.to_ascii_lowercase();
    let k = k.strip_prefix("lr_").unwrap_or(&k);
    k.strip_prefix("export_").unwrap_or(k).to_string()
}

/// Most settings with no counterpart here one preset's report names; the rest are counted.
pub const MAX_UNREAD_LISTED: usize = 50;

/// A Lightroom preset's settings table that remembers which keys were looked at, so the keys
/// nothing looked at can be reported by name (FX-222) instead of dropped.
struct Src<'a> {
    v: &'a Lua,
    /// [`canon`] of every key read.
    read: std::cell::RefCell<std::collections::HashSet<String>>,
    /// Keys that don't apply to this preset (another format's, a switch that is off): not reported.
    quiet: std::cell::RefCell<Vec<String>>,
}

impl<'a> Src<'a> {
    fn new(v: &'a Lua) -> Self {
        Src { v, read: Default::default(), quiet: Default::default() }
    }

    fn get(&self, k: &str) -> Option<&'a Lua> {
        let (key, found) = lfind(self.v, k)?;
        self.read.borrow_mut().insert(canon(key));
        Some(found)
    }

    fn str(&self, k: &str) -> Option<&'a str> {
        self.get(k).and_then(Lua::str)
    }

    fn num(&self, k: &str) -> Option<f64> {
        num_of(self.get(k)?)
    }

    fn bool(&self, k: &str) -> Option<bool> {
        bool_of(self.get(k)?)
    }

    /// These keys, which this preset's other settings make irrelevant, are not reported.
    fn quiet(&self, keys: &[&str]) {
        self.quiet.borrow_mut().extend(keys.iter().map(|k| canon(k)));
    }

    /// Every key starting with `prefix` (after [`canon`]) is not reported.
    fn quiet_prefix(&self, prefix: &str) {
        self.quiet.borrow_mut().push(format!("{prefix}*"));
    }

    /// The report rows for the settings nothing read: `(key as the file spells it, row)`, in file
    /// order, a key once however it is spelled, and how many there are in all.
    fn unread(&self) -> (Vec<String>, usize) {
        let Lua::Table(items, fields) = self.v else { return (Vec::new(), 0) };
        let read = self.read.borrow();
        let quiet = self.quiet.borrow();
        let silent = |c: &str| {
            quiet.iter().any(|q| match q.strip_suffix('*') {
                Some(prefix) => c.starts_with(prefix),
                None => q == c,
            })
        };
        let mut seen = std::collections::HashSet::new();
        let mut rows = Vec::new();
        let mut total = 0;
        for (key, value) in fields {
            let c = canon(key);
            if matches!(value, Lua::Nil) || read.contains(&c) || silent(&c) || !seen.insert(c.clone()) {
                continue;
            }
            total += 1;
            if rows.len() < MAX_UNREAD_LISTED {
                let name: String = key.chars().take(64).collect();
                let what = "no counterpart here";
                let value = match value {
                    Lua::Bool(b) => format!(" = {b}"),
                    Lua::Num(n) if n.is_finite() => format!(" = {n}"),
                    _ => String::new(),
                };
                rows.push(format!("setting `{name}`{value} ({what})"));
            }
        }
        if !items.is_empty() {
            total += 1;
            if rows.len() < MAX_UNREAD_LISTED {
                rows.push(format!("{} unnamed entries in the settings (no counterpart here)", items.len()));
            }
        }
        (rows, total)
    }
}

/// The colour space a Lightroom Classic preset names: the spellings only Lightroom uses, then
/// whatever [`OutputSpace::parse`] takes, so a name the exporter accepts is never reported as
/// unknown here (FX-223).
fn lr_color_space(name: &str) -> Option<OutputSpace> {
    // Lightroom-only spellings, as `parse` reads names: letters and digits, lower case
    let key: String = name.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
    match key.as_str() {
        "srgbiec6196621" => Some(OutputSpace::Srgb),
        "p3d65" => Some(OutputSpace::DisplayP3),
        "hdrrec2020" => Some(OutputSpace::Rec2020),
        _ => OutputSpace::parse(name),
    }
}

/// A colour space as the export parameter `colorSpace` names it.
fn color_space_param(space: OutputSpace) -> &'static str {
    match space {
        OutputSpace::Srgb => "srgb",
        OutputSpace::DisplayP3 => "displayP3",
        OutputSpace::AdobeRgb => "adobeRgb",
        OutputSpace::ProPhoto => "proPhoto",
        OutputSpace::Rec2020 => "rec2020",
    }
}

/// The settings of a Lightroom Classic export preset's `value` table as `app.export` params, with
/// what couldn't be carried over.
pub fn lr_export_params(v: &Lua) -> (Map<String, Value>, Vec<String>) {
    let src = &Src::new(v);
    let mut o = Map::new();
    let mut unmapped: Vec<String> = Vec::new();
    // ---- where to
    if let Some(service) = src.str("exportServiceProvider").filter(|s| !s.eq_ignore_ascii_case("com.adobe.ag.export.file")) {
        unmapped.push(format!("export service `{service}` (exported to files instead)"));
    }
    let folder = src.str("export_destinationPathPrefix").map(str::trim).filter(|p| !p.is_empty());
    match src.str("export_destinationType").map(str::to_ascii_lowercase).as_deref() {
        Some("sourcefolder" | "sameasoriginal") => {
            o.insert("destinationMode".into(), json!("sameAsOriginal"));
        }
        Some("pickfolderlater" | "picklater" | "chooselater") => {
            o.insert("destinationMode".into(), json!("chooseLater"));
        }
        Some("specificfolder") | None => {
            if let Some(f) = folder {
                o.insert("destinationMode".into(), json!("specificFolder"));
                o.insert("dir".into(), json!(f));
                if !std::path::Path::new(f).is_dir() {
                    unmapped.push(format!("folder `{f}` (not on this computer: made when exporting)"));
                }
            }
        }
        Some(other) => unmapped.push(format!("destination `{other}` (choose the folder in the Export dialog)")),
    }
    if src.bool("export_useParentFolder") == Some(true) {
        unmapped.push("put in parent folder".into());
    }
    if src.bool("export_useSubfolder") != Some(true) {
        src.quiet(&["export_destinationPathSuffix"]);
    }
    if src.bool("export_useSubfolder") == Some(true)
        && let Some(sub) = src.str("export_destinationPathSuffix").map(str::trim).filter(|s| !s.is_empty())
    {
        match subfolder_problem(sub) {
            None => {
                o.insert("subfolder".into(), json!(sub));
            }
            Some(why) => unmapped.push(format!("subfolder `{sub}` ({why})")),
        }
    }
    match src.str("export_collisionHandling").map(str::to_ascii_lowercase).as_deref() {
        Some("overwrite" | "overwritewithoutwarning") => {
            o.insert("conflict".into(), json!("overwrite"));
        }
        Some("skip") => {
            o.insert("conflict".into(), json!("skip"));
        }
        // Lightroom's "Rename" is our Add number; "Ask what to do" has no counterpart (we never stop an export to ask)
        Some("rename") | None => {}
        Some("ask") => unmapped.push(
            "existing files `ask` (Lightroom's \"Ask what to do\" has no counterpart here: the preset adds a number to a name that exists, set If file exists in the Export dialog for Overwrite or Skip)".into(),
        ),
        Some(other) => unmapped.push(format!("existing files `{other}`")),
    }
    // ---- file naming
    // the archived form of the tokens says what `tokens` does
    src.quiet(&["tokensArchivedToString2"]);
    if src.bool("renamingTokensOn") != Some(true) {
        src.quiet(&["tokens", "tokenCustomString", "initialSequenceNumber"]);
    }
    if src.bool("renamingTokensOn") == Some(true) {
        let tokens =
            src.str("tokens").filter(|t| !t.trim().is_empty()).or_else(|| src.str("tokensArchivedToString2").filter(|t| !t.trim().is_empty()));
        if let Some(tokens) = tokens {
            let (naming, unknown) = lr_naming(tokens);
            o.insert("naming".into(), json!(naming));
            unmapped.extend(unknown.into_iter().map(|t| format!("file name token `{t}`")));
        }
        if let Some(c) = src.str("tokenCustomString") {
            o.insert("customText".into(), json!(c));
        }
        if let Some(n) = src.num("initialSequenceNumber").filter(|n| (f64::from(START_NUMBER_RANGE.0)..=f64::from(START_NUMBER_RANGE.1)).contains(n))
        {
            o.insert("startNumber".into(), json!(n.round() as i64));
        }
    }
    if src.str("extensionCase").is_some_and(|c| c.eq_ignore_ascii_case("uppercase") || c.eq_ignore_ascii_case("ucase")) {
        unmapped.push("uppercase file extension (lowercase written instead)".into());
    }
    // ---- file settings
    let format = src.str("format").unwrap_or("JPEG");
    let ours = match format.trim().to_ascii_uppercase().as_str() {
        "JPEG" | "JPG" => Some("jpeg"),
        "TIFF" | "TIF" => Some("tiff"),
        "PSD" => Some("psd"),
        "PNG" => Some("png"),
        "DNG" => {
            if src.str("dng_conversionMethod").is_some_and(|m| m.eq_ignore_ascii_case("convertToLinear")) {
                Some("renderedDng")
            } else {
                Some("dng")
            }
        }
        "ORIGINAL" => Some("original"),
        "AVIF" => Some("avif"),
        "JXL" | "JPEGXL" | "JPEG_XL" | "JPEG XL" => Some("jxl"),
        "WEBP" => Some("webp"),
        _ => None,
    };
    match ours {
        Some(f) => {
            o.insert("format".into(), json!(f));
        }
        None => unmapped.push(format!("format `{format}` (JPEG instead)")),
    }
    // Lightroom stores every format's settings in each preset: those of the formats not chosen are
    // not about this preset (a format we don't know leaves them all to be reported)
    if let Some(ours) = ours {
        let own = match ours {
            "renderedDng" => "dng",
            "original" => "",
            f => f,
        };
        for other in ["jpeg", "tiff", "psd", "png", "dng", "jxl", "avif", "heic", "webp"] {
            if other != own {
                src.quiet_prefix(&format!("{other}_"));
            }
        }
    }
    let quality_keys: &[&str] = match ours {
        Some("avif") => &["avif_quality", "jpeg_quality", "jxl_quality", "heic_quality", "quality"],
        Some("jxl") => &["jxl_quality", "jpeg_quality", "avif_quality", "heic_quality", "quality"],
        _ => &["jpeg_quality", "avif_quality", "jxl_quality", "heic_quality", "quality"],
    };
    let quality = quality_keys.iter().find_map(|k| src.num(k));
    // the other formats' quality settings, which Lightroom stores in every preset
    src.quiet(quality_keys);
    if let Some(q) = quality.filter(|q| *q >= 0.0) {
        // 0..1 in Lightroom; tolerate 0..100
        let q = if q <= 1.0 { q * 100.0 } else { q };
        o.insert("quality".into(), json!(q.round().clamp(1.0, 100.0) as i64));
    }
    if src.bool("jpeg_useLimitSize") != Some(true) {
        src.quiet(&["jpeg_limitSize"]);
    }
    if src.bool("jpeg_useLimitSize") == Some(true)
        && let Some(kb) = src.num("jpeg_limitSize").filter(|k| *k >= 1.0 && *k <= f64::from(LIMIT_KB_RANGE.1))
    {
        o.insert("limitKb".into(), json!(kb.round() as i64));
    }
    if let Some(space) = src.str("export_colorSpace") {
        match lr_color_space(space) {
            Some(ours) => {
                o.insert("colorSpace".into(), json!(color_space_param(ours)));
            }
            None => unmapped.push(format!("colour space `{}` (sRGB instead)", space.chars().take(64).collect::<String>())),
        }
    }
    if let Some(b) = src.num("export_bitDepth").map(|b| b.round() as i64).filter(|b| matches!(b, 8 | 10 | 16 | 32)) {
        o.insert("bitDepth".into(), json!(b));
    }
    match src.str("tiff_compressionMethod").map(str::to_ascii_lowercase).as_deref() {
        Some(m) if m.ends_with("none") => {
            o.insert("tiffCompression".into(), json!("none"));
        }
        Some(m) if m.ends_with("lzw") => {
            o.insert("tiffCompression".into(), json!("lzw"));
        }
        Some(m) if m.ends_with("zip") || m.ends_with("deflate") => {
            o.insert("tiffCompression".into(), json!("zip"));
        }
        _ => {}
    }
    if ours == Some("dng") {
        if src.bool("dng_lossyCompression") == Some(true) {
            o.insert("dngCompression".into(), json!("lossy"));
        } else if src.bool("dng_compressed") == Some(false) {
            o.insert("dngCompression".into(), json!("uncompressed"));
        } else if src.bool("dng_compressed") == Some(true) {
            o.insert("dngCompression".into(), json!("lossless"));
        }
        if src.bool("dng_embedRAW") == Some(true) {
            unmapped.push("embed original raw file in DNG".into());
        }
    }
    if src.bool("hdrOutput") == Some(true) {
        o.insert("hdr".into(), json!(true));
    }
    if src.bool("jxl_lossless") == Some(true) {
        o.insert("jxlLossless".into(), json!(true));
    }
    // ---- image sizing: pixels from the units and resolution
    let res = src.num("size_resolution").filter(|r| *r > 0.0 && *r < 1.0e6);
    let per_cm = src.str("size_resolutionUnits").is_some_and(|u| {
        let u = u.to_ascii_lowercase();
        u.starts_with("cm") || u == "centimeters" || u == "pixelspercentimeter" || u == "ppc"
    });
    let ppi = res.map(|r| if per_cm { r * 2.54 } else { r });
    if let Some(p) = ppi {
        o.insert("ppi".into(), json!(p.round().clamp(f64::from(PPI_RANGE.0), f64::from(PPI_RANGE.1)) as i64));
    }
    let constrain = src.bool("size_doConstrain").or_else(|| src.bool("size_userWantsConstrain"));
    // the other spelling of the switch, and the sizes of the kinds of resizing not asked for
    src.quiet(&["size_userWantsConstrain", "size_dimension", "size_megapixels", "size_percentage"]);
    if constrain != Some(true) {
        src.quiet(&["size_units", "size_maxWidth", "size_maxHeight", "size_resizeType", "size_doNotEnlarge"]);
    }
    if constrain == Some(true) {
        let units = src.str("size_units").map(str::to_ascii_lowercase).unwrap_or_else(|| "pixels".into());
        let px = |n: f64| -> f64 {
            let r = ppi.unwrap_or(240.0);
            match units.as_str() {
                "inch" | "inches" | "in" => n * r,
                "cm" | "centimeters" => n * r / 2.54,
                _ => n,
            }
        };
        let w = src.num("size_maxWidth").or_else(|| src.num("size_dimension")).filter(|n| *n > 0.0).map(px);
        let h = src.num("size_maxHeight").or_else(|| src.num("size_dimension")).filter(|n| *n > 0.0).map(px);
        let whole = |n: f64| json!(n.round().clamp(1.0, 1.0e6) as i64);
        match src.str("size_resizeType").map(str::to_ascii_lowercase).as_deref() {
            Some("longedge" | "long" | "l") => {
                if let Some(n) = w.into_iter().chain(h).reduce(f64::max) {
                    o.insert("longEdge".into(), whole(n));
                }
            }
            Some("shortedge" | "short" | "s") => {
                if let Some(n) = w.into_iter().chain(h).reduce(f64::max) {
                    o.insert("shortEdge".into(), whole(n));
                }
            }
            Some("width" | "w") => {
                if let Some(n) = w.or(h) {
                    o.insert("width".into(), whole(n));
                }
            }
            Some("height" | "h") => {
                if let Some(n) = h.or(w) {
                    o.insert("height".into(), whole(n));
                }
            }
            Some("megapixels" | "mp") => match src.num("size_megapixels") {
                Some(mp) if mp > 0.0 && mp < 1.0e4 => {
                    o.insert("megapixels".into(), json!(mp));
                }
                Some(mp) => unmapped.push(format!("resize to {mp} megapixels (out of range: the size is not carried over)")),
                None => {}
            },
            Some("percentage" | "percent" | "pct") => match src.num("size_percentage") {
                Some(pc) if pc > 0.0 && pc <= 1.0e4 => {
                    o.insert("percent".into(), json!(pc));
                }
                Some(pc) => unmapped.push(format!("resize to {pc} percent (out of range: the size is not carried over)")),
                None => {}
            },
            Some("dimensions" | "dim") => match (w, h) {
                (Some(w), Some(h)) => {
                    o.insert("width".into(), whole(w));
                    o.insert("height".into(), whole(h));
                    o.insert("fit".into(), json!("dimensions"));
                }
                (Some(w), None) => {
                    o.insert("width".into(), whole(w));
                }
                (None, Some(h)) => {
                    o.insert("height".into(), whole(h));
                }
                (None, None) => {}
            },
            // width & height: fit inside W × H
            Some("wh" | "widthheight" | "widthandheight") | None => match (w, h) {
                (Some(w), Some(h)) => {
                    o.insert("width".into(), whole(w));
                    o.insert("height".into(), whole(h));
                    o.insert("fit".into(), json!("widthHeight"));
                }
                (Some(w), None) => {
                    o.insert("width".into(), whole(w));
                }
                (None, Some(h)) => {
                    o.insert("height".into(), whole(h));
                }
                (None, None) => {}
            },
            Some(other) => unmapped.push(format!("resize to `{other}` (full size instead)")),
        }
        if let Some(b) = src.bool("size_doNotEnlarge") {
            o.insert("dontEnlarge".into(), json!(b));
        }
    } else if constrain == Some(false) || src.str("format").is_some() {
        o.insert("longEdge".into(), json!(0)); // full size
    }
    // ---- output sharpening
    if src.bool("outputSharpeningOn") != Some(true) {
        src.quiet(&["outputSharpeningMedia", "outputSharpeningLevel"]);
    }
    if src.bool("outputSharpeningOn") == Some(true) {
        let media = src.str("outputSharpeningMedia").map(str::to_ascii_lowercase).unwrap_or_else(|| "screen".into());
        let media = match media.as_str() {
            "matte" | "mattepaper" | "matte_paper" => "matte",
            "glossy" | "glossypaper" | "glossy_paper" => "glossy",
            _ => "screen",
        };
        o.insert("sharpen".into(), json!(media));
        let level = match src.num("outputSharpeningLevel").map(|l| l.round() as i64) {
            Some(1) => "low",
            Some(3) => "high",
            Some(_) => "standard",
            None => match src.str("outputSharpeningLevel").map(str::to_ascii_lowercase).as_deref() {
                Some("low") => "low",
                Some("high") => "high",
                _ => "standard",
            },
        };
        o.insert("sharpenAmount".into(), json!(level));
    } else if src.bool("outputSharpeningOn") == Some(false) {
        o.insert("sharpen".into(), json!("none"));
    }
    // ---- metadata
    let policy = src.str("embeddedMetadataOption").map(|s| s.to_ascii_lowercase());
    // the option is unknown or unreadable: nothing is embedded, and nothing below loosens that
    let mut closed = false;
    match policy.as_deref() {
        Some("all") => {
            o.insert("metadata".into(), json!("all"));
        }
        Some("allexceptcamerainfo" | "allexceptcameraandcamerarawinfo" | "allexceptcamerarawinfo" | "allexceptcamera") => {
            o.insert("metadata".into(), json!(if policy.as_deref() == Some("allexceptcamerarawinfo") { "all" } else { "allExceptCamera" }));
        }
        Some("copyrightonly" | "copyright") => {
            o.insert("metadata".into(), json!("copyright"));
        }
        Some("copyrightandcontactonly" | "copyrightandcontact") => {
            o.insert("metadata".into(), json!("copyrightContact"));
        }
        Some("none") => {
            o.insert("metadata".into(), json!("none"));
        }
        // an option this table doesn't know fails closed: nothing is embedded, and the report says so (FX-184)
        Some(other) => {
            closed = true;
            o.insert("metadata".into(), json!("none"));
            unmapped.push(format!("metadata `{other}` (not known: no metadata is embedded; choose a setting in the Export dialog)"));
        }
        None if src.get("embeddedMetadataOption").is_some() => {
            closed = true;
            o.insert("metadata".into(), json!("none"));
            unmapped.push("metadata (not readable: no metadata is embedded; choose a setting in the Export dialog)".into());
        }
        None => {}
    }
    let minimize = src.bool("minimizeEmbeddedMetadata");
    // stated but not readable as on or off: taken as on, and the report says so
    let unreadable = minimize.is_none() && src.get("minimizeEmbeddedMetadata").is_some();
    if unreadable {
        unmapped.push("minimize embedded metadata (not readable as on or off: taken as on)".into());
    }
    if (minimize == Some(true) || unreadable)
        && !closed
        && !matches!(policy.as_deref(), Some("copyrightonly" | "copyright" | "copyrightandcontactonly" | "copyrightandcontact" | "none"))
    {
        o.insert("metadata".into(), json!("copyright"));
    }
    match src.bool("removeLocationMetadata") {
        Some(b) => {
            o.insert("removeLocation".into(), json!(b));
        }
        // stated but not readable as on or off: location is removed, and the report says so (FX-184)
        None if src.get("removeLocationMetadata").is_some() => {
            o.insert("removeLocation".into(), json!(true));
            unmapped.push("remove location info (not readable as on or off: location is removed)".into());
        }
        None => {}
    }
    // ---- what the app can't do (reported when it is on)
    if src.bool("useWatermark") == Some(true) {
        unmapped.push("watermark (pick one in the Export dialog)".into());
    }
    // the watermark's id is said by that row, or means nothing with the watermark off
    if src.get("useWatermark").is_some() {
        src.quiet_prefix("watermark");
    }
    if matches!(src.get("exportFiltersFromPlugins"), Some(Lua::Table(a, m)) if !a.is_empty() || !m.is_empty()) {
        unmapped.push("post-processing plug-in actions".into());
    }
    if src
        .str("export_postProcessing")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .is_some_and(|p| !p.eq_ignore_ascii_case("doNothing") && !p.eq_ignore_ascii_case("none"))
    {
        unmapped.push("after export action".into());
    }
    if src.bool("reimportExportedPhoto") == Some(true) {
        unmapped.push("add to this catalog".into());
    }
    // Remove Person Info: person keywords stay out of the files (FX-142); with it off they go out
    // as keywords, but face regions are never written
    match src.bool("removeFaceMetadata") {
        Some(true) => {
            o.insert("removePersonInfo".into(), json!(true));
        }
        Some(false) => unmapped.push("person info (face regions are never written)".into()),
        None if src.get("removeFaceMetadata").is_some() => {
            o.insert("removePersonInfo".into(), json!(true));
            unmapped.push("remove person info (not readable as on or off: person info is removed)".into());
        }
        None => {}
    }
    // Lightroom's person-name switches: off means the files must not name people, which only Remove Person Info does
    // here, so off (or a value that can't be read) turns it on (#1817, as an unreadable privacy value does, FX-142);
    // on is named, since the person keywords then go out as keywords and face regions are never written
    for (key, what) in [("includeFaceTagsAsKeywords", "person names as keywords"), ("includeFaceTagsInIptc", "person names in IPTC")] {
        let Some((name, value)) = lfind(src.v, key).filter(|(_, v)| !matches!(v, Lua::Nil)) else { continue };
        let _ = src.get(key);
        let name: String = name.chars().take(64).collect();
        match bool_of(value) {
            Some(true) => unmapped.push(format!(
                "setting `{name}` = true ({what}: not carried over; turn on Remove Person Info in the Export dialog to keep names out of the files)"
            )),
            off => {
                o.insert("removePersonInfo".into(), json!(true));
                let value = if off.is_some() { " = false" } else { "" };
                unmapped.push(format!(
                    "setting `{name}`{value} ({what} left out: Remove Person Info is turned on, which keeps person keywords out of the files)"
                ));
            }
        }
    }
    let no_videos = src.bool("includeVideoFiles") == Some(false);
    if src.str("export_videoFileHandling").is_some_and(|s| s.eq_ignore_ascii_case("exclude")) || no_videos {
        unmapped.push("exclude video files".into());
    }
    // every setting nothing above looked at is named (FX-222): the person-name privacy settings
    // among them say what they were for
    let (rest, total) = src.unread();
    unmapped.extend(rest.iter().cloned());
    if total > rest.len() {
        unmapped.push(format!("and {} more settings with no counterpart here (not listed)", total - rest.len()));
    }
    let mut params = Value::Object(o);
    // Lightroom Classic stores `export_bitDepth = 16` in the table even when `format = "JPEG"`
    ExportOptions::drop_unfit_depth(&mut params, Default::default());
    let o = match params {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    (o, unmapped)
}

/// The export preset in a Lightroom Classic `.lrtemplate`, or `None` when the file is another
/// kind of template. A file that is not Lua at all is its parse error when `wanted` (the person
/// asked for export presets), else `None`: it may be another kind's to report.
fn from_lrtemplate(file: &str, text: &str, wanted: bool) -> Option<std::result::Result<Found, String>> {
    let root = match parse_lua(text) {
        Ok(root) => root,
        Err(e) => return wanted.then(|| Err(format!("not readable: {e}"))),
    };
    let value = root.get("value");
    let kind = root.get("type").and_then(Lua::str).map(str::trim);
    let typed =
        kind.is_some_and(|t| t.eq_ignore_ascii_case("export") || t.eq_ignore_ascii_case("exportpreset") || t.eq_ignore_ascii_case("export_preset"));
    let other_kind = kind.is_some_and(|t| !t.is_empty() && !typed);
    let looks = !other_kind
        && value.is_some_and(|v| {
            v.get("settings").is_none()
                && (lget(v, "format").is_some()
                    || lget(v, "exportServiceProvider").is_some()
                    || lget(v, "export_destinationType").is_some()
                    || lget(v, "jpeg_quality").is_some()
                    || lget(v, "size_doConstrain").is_some())
        });
    if !typed && !looks {
        return None;
    }
    let Some(v @ Lua::Table(..)) = value else { return Some(Err("an export preset without a `value` table".into())) };
    let name = root
        .get("title")
        .and_then(Lua::str)
        .or_else(|| root.get("internalName").and_then(Lua::str))
        .map(delocalize)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| stem_of(file, "Export Preset"));
    let (params, unmapped) = lr_export_params(v);
    let params = Value::Object(params);
    if let Err(e) = ExportOptions::validate("export.importPresets", &params) {
        return Some(Err(e.to_string()));
    }
    Some(Ok(Found { preset: ExportPreset { name, params, unmapped, ..Default::default() }, file: file.to_string() }))
}

/// Our own `.lcexport` file: unknown keys (a newer version's) are dropped and reported, a preset
/// the exporter would refuse is skipped, and said so with its reason (FX-221). A `.lcexport` is
/// ours, so one that can't be read says why; a `.json` does only when `wanted` (else `None`:
/// it may be anything).
fn from_native(file: &str, text: &str, wanted: bool) -> Option<std::result::Result<Parsed, String>> {
    let ours = ext_of(file) == EXPORT_PRESET_EXT;
    let v: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => return (ours || wanted).then(|| Err(format!("not readable: {e}"))),
    };
    if v.get("format").and_then(Value::as_str) != Some(FILE_FORMAT) {
        return ours.then(|| Err(format!("not an export preset file (its `format` is not `{FILE_FORMAT}`)")));
    }
    let Some(list) = v.get("presets").and_then(Value::as_array) else { return Some(Err("no `presets` list".into())) };
    let mut out = Parsed::default();
    // one more than the import's cap is read, enough for [`gather`] to say the rest were left out
    for (i, p) in list.iter().enumerate().take(MAX_PRESETS + 1) {
        let label = |name: Option<&str>| match name {
            Some(n) => format!("preset `{}`", n.chars().take(64).collect::<String>()),
            None => format!("preset {} in the file", i + 1),
        };
        let Some(name) = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()) else {
            out.skipped.add(file.to_string(), format!("{}: skipped, it has no name", label(None)));
            continue;
        };
        let Some(raw) = p.get("params").filter(|x| x.is_object()) else {
            out.skipped.add(file.to_string(), format!("{}: skipped, its settings (`params`) are missing or not an object", label(Some(name))));
            continue;
        };
        let params = ExportOptions::known_keys_only(raw);
        let unmapped: Vec<String> = raw.as_object().into_iter().flatten().map(|(k, _)| k.clone()).filter(|k| params.get(k).is_none()).collect();
        let mut params = params;
        // the parameters that name one export run (which photos, where, which preset, …) are not preset settings: they are
        // dropped here without a report line, which is kept for settings that were really not carried over
        if let Some(o) = params.as_object_mut() {
            o.retain(|k, _| !matches!(k.as_str(), "ids" | "id" | "path" | "preset" | "background" | "pluginDestination"));
        }
        if let Err(e) = ExportOptions::validate("export.importPresets", &params) {
            out.skipped.add(file.to_string(), format!("{}: skipped, the exporter would refuse it: {e}", label(Some(name))));
            continue;
        }
        out.found.push(Found {
            preset: ExportPreset { name: name.chars().take(256).collect(), params, unmapped, ..Default::default() },
            file: file.to_string(),
        });
    }
    if list.len() > MAX_PRESETS + 1 {
        out.skipped.add(file.to_string(), format!("only the first {} presets of this file were read", MAX_PRESETS + 1));
    }
    if list.is_empty() {
        out.skipped.add(file.to_string(), "the file lists no export presets".into());
    }
    Some(Ok(out))
}

/// The export presets in file `file` (`bytes`) and what was left out, or `None` when it holds
/// none of either. Zips are looked into (one level). For an import that also takes other kinds
/// of preset: a `.json` or `.lrtemplate` that can't be read is left to them.
pub fn parse_bytes(file: &str, bytes: &[u8]) -> Option<std::result::Result<Parsed, String>> {
    parse_as(file, bytes, false)
}

/// [`parse_bytes`]; with `wanted`, the files are meant to be export presets, so every one that
/// can't be read says why.
fn parse_as(file: &str, bytes: &[u8], wanted: bool) -> Option<std::result::Result<Parsed, String>> {
    let text = || String::from_utf8_lossy(bytes).trim_start_matches('\u{feff}').to_string();
    match ext_of(file).as_str() {
        "lrtemplate" => from_lrtemplate(file, &text(), wanted).map(|r| r.map(|f| Parsed { found: vec![f], skipped: Skipped::default() })),
        "zip" => {
            let entries = crate::preset_import::read_zip_noting(bytes)?;
            let mut out = Parsed::default();
            for (inner, data) in entries {
                // past the import's cap nothing more is added: one more than it is enough for [`gather`] to say so
                if out.found.len() > MAX_PRESETS {
                    break;
                }
                let at = format!("{file}/{inner}");
                if ext_of(&inner) == "zip" {
                    out.skipped.add(at, "a zip inside a zip: export presets in it are not read".into());
                    continue;
                }
                match parse_as(&at, &data, wanted) {
                    Some(Ok(p)) => {
                        out.found.extend(p.found);
                        out.skipped.append(p.skipped);
                    }
                    Some(Err(e)) => out.skipped.add(at, e),
                    // not an export preset: a develop preset or another file of the bundle
                    None => {}
                }
            }
            (!out.found.is_empty() || !out.skipped.is_empty()).then_some(Ok(out))
        }
        e if e == EXPORT_PRESET_EXT || e == "json" => from_native(file, &text(), wanted),
        _ => None,
    }
}

/// Add the presets of `parsed` (found in `file`) to `found`, at most [`MAX_PRESETS`] in all; those
/// past it are left out, with a line in `failed` saying so. What the file held that was skipped
/// goes to `failed` too, each with its reason (FX-221).
pub(crate) fn gather(found: &mut Vec<Found>, parsed: Parsed, file: &str, failed: &mut Vec<Value>) {
    let Parsed { found: list, skipped } = parsed;
    failed.extend(skipped.rows(file));
    let room = MAX_PRESETS.saturating_sub(found.len());
    if list.len() > room {
        failed.push(json!([file, format!("one import adds at most {MAX_PRESETS} export presets: the rest of this file's were not imported")]));
    }
    found.extend(list.into_iter().take(room));
}

/// Add what was found: identical (name and settings) presets are skipped, a name in use (or a
/// built-in's) gets ` (2)`. Saves the library prefs once → the report rows. The names and
/// settings in use are indexed once, so the time grows with the number of presets, not its square.
pub fn add_found(s: &mut Session, found: Vec<Found>, dry: bool) -> Result<Vec<Value>> {
    let builtins: Vec<String> = builtin_presets().into_iter().map(|b| b.name).collect();
    let mut names = FreeNames::new(builtins.iter().map(String::as_str).chain(s.export_presets.iter().map(|x| x.name.as_str())));
    // a preset as (lower-case name, settings as JSON text: object keys sorted, so equal settings give equal text; a custom
    // metadata selection in its fixed order, so the same groups in another order are the same settings)
    let key = |name: &str, params: &Value| {
        let mut p = params.clone();
        if let Some(f) = p.get_mut("metadataFields").filter(|f| f.is_array()) {
            *f = crate::export::MetadataFields::from_json(Some(f)).to_json();
        }
        (name.to_ascii_lowercase(), p.to_string())
    };
    let mut have: std::collections::HashSet<(String, String)> = s.export_presets.iter().map(|x| key(&x.name, &x.params)).collect();
    let mut rows = Vec::new();
    let mut changed = false;
    for f in found.into_iter().take(MAX_PRESETS) {
        if have.contains(&key(&f.preset.name, &f.preset.params)) {
            rows.push(json!({"name": f.preset.name, "file": f.file, "unmapped": f.preset.unmapped, "skipped": true}));
            continue;
        }
        let name = names.claim(&f.preset.name);
        rows.push(json!({"name": name, "file": f.file, "unmapped": f.preset.unmapped, "params": f.preset.params}));
        // also on a dry run, so it lists what a real import would add
        have.insert(key(&name, &f.preset.params));
        if !dry {
            s.export_presets.push(ExportPreset { name, params: f.preset.params, unmapped: f.preset.unmapped, group: String::new() });
            changed = true;
        }
    }
    if changed {
        s.save_prefs()?;
    }
    Ok(rows)
}

/// `key` as a list of text: absent or null is `None`; a value that is not an array, or an entry that
/// is not a string, is an error naming the parameter, never a dropped entry or "everything"
/// (`dryRun` and `names` of these commands decide what is written, so a wrong type must not pass).
fn strict_strings(p: &Value, key: &str, cmd: &str, what: &str) -> Result<Option<Vec<String>>> {
    let list = match p.get(key) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(a)) => a,
        Some(v) => return Err(bad(cmd, format!("`{key}` must be an array of {what}, got {v}"))),
    };
    list.iter()
        .enumerate()
        .map(|(i, v)| {
            v.as_str().map(str::to_string).ok_or_else(|| bad(cmd, format!("`{key}` must be an array of {what}, but entry {} is {v}", i + 1)))
        })
        .collect::<Result<Vec<_>>>()
        .map(Some)
}

/// `dryRun`: absent or null is `false`; anything but `true` / `false` is an error (a string `"true"`
/// must not run the import for real).
fn dry_run(p: &Value, cmd: &str) -> Result<bool> {
    match p.get("dryRun") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(v) => Err(bad(cmd, format!("`dryRun` must be true or false, got {v}"))),
    }
}

/// The `failed` rows `[folder, reason]` for what the walks of the named folders left out: a walk cut
/// at `limits`, and folders that could not be listed (files that are not presets are not a failure and are not listed).
fn walk_rows(folders: &[FolderWalk], limits: crate::walk::Limits) -> Vec<Value> {
    let mut rows = Vec::new();
    for f in folders {
        if f.truncated {
            rows.push(json!([
                f.folder,
                format!(
                    "the folder walk stopped at its limit ({} levels deep or {} entries): export presets further down were not read",
                    limits.max_depth, limits.max_entries
                )
            ]));
        }
        if f.unreadable > 0 {
            let which = if f.unreadable == 1 { "1 folder inside".to_string() } else { format!("{} folders inside", f.unreadable) };
            rows.push(json!([f.folder, format!("{which} could not be listed (no permission, or gone offline): their export presets were not read")]));
        }
    }
    rows
}

fn import(s: &mut Session, p: &Value) -> Result<Value> {
    import_with(s, p, crate::walk::Limits::default())
}

fn import_with(s: &mut Session, p: &Value, limits: crate::walk::Limits) -> Result<Value> {
    const C: &str = "export.importPresets";
    let paths = strict_strings(p, "paths", C, "file or folder paths")?.filter(|v| !v.is_empty()).ok_or_else(|| bad(C, "missing `paths`"))?;
    let dry = dry_run(p, C)?;
    let mut found = Vec::new();
    let mut failed = Vec::new();
    let expanded = crate::presets::expand_preset_paths_reporting(&paths, &mut std::collections::HashSet::new(), limits);
    failed.extend(walk_rows(&expanded.folders, limits));
    for f in expanded.files {
        let bytes = match super::mask_effect_files::read_capped(&f) {
            Ok(b) => b,
            Err(e) => {
                failed.push(json!([f, e]));
                continue;
            }
        };
        crate::preset_import::forget_unreadable_zip();
        // a file the person named is meant to be an export preset, so one that can't be read says why. A file a folder walk
        // found only has a preset's extension (a `.json` of a project, a `.lrtemplate` of another kind, a sidecar `.xmp`):
        // when it is not an export preset it is skipped without a row, as the manual says
        let named = !expanded.walked.contains(&f);
        match parse_as(&f, &bytes, named) {
            Some(Ok(parsed)) => gather(&mut found, parsed, &f, &mut failed),
            Some(Err(e)) => failed.push(json!([f, e])),
            // (a zip that could not be read says why: it is no export preset of the wrong kind)
            None => match crate::preset_import::take_unreadable_zip() {
                Some(why) => failed.push(json!([f, why])),
                None if named => failed.push(json!([f, "not an export preset"])),
                None => {}
            },
        }
    }
    let imported = add_found(s, found, dry)?;
    Ok(json!({"imported": imported, "failed": failed}))
}

fn export(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "export.exportPresets";
    let path = str_param(p, "path").filter(|x| !x.trim().is_empty()).ok_or_else(|| bad(C, "missing `path`"))?;
    let mut path = std::path::PathBuf::from(path);
    if path.extension().is_none() {
        path.set_extension(EXPORT_PRESET_EXT);
    }
    let names = strict_strings(p, "names", C, "preset names")?;
    let chosen: Vec<ExportPreset> = s
        .export_presets
        .iter()
        .filter(|x| names.as_ref().is_none_or(|n| n.iter().any(|y| y.eq_ignore_ascii_case(&x.name))))
        .map(|x| ExportPreset { name: x.name.clone(), params: x.params.clone(), ..Default::default() })
        .collect();
    if chosen.is_empty() {
        return Err(bad(C, "no user export presets to export (save one first, or check `names`)"));
    }
    let count = chosen.len();
    let text =
        serde_json::to_string_pretty(&PresetFile { format: FILE_FORMAT.into(), version: 1, presets: chosen }).map_err(|e| bad(C, e.to_string()))?;
    let target = path.to_string_lossy().to_string();
    s.check_write_target(&target).map_err(|e| bad(C, e))?;
    crate::export::write_file_durable(&target, text.as_bytes()).map_err(crate::EngineError::Other)?;
    Ok(json!({"path": target, "count": count}))
}

fn rename(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "export.renamePreset";
    let name = str_param(p, "name").map(str::trim).ok_or_else(|| bad(C, "missing `name`"))?.to_string();
    let new = str_param(p, "newName").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(C, "missing `newName`"))?.to_string();
    if builtin_presets().iter().any(|b| b.name.eq_ignore_ascii_case(&new)) {
        return Err(bad(C, format!("`{new}` is a built-in preset; choose another name")));
    }
    if !new.eq_ignore_ascii_case(&name) && s.export_presets.iter().any(|x| x.name.eq_ignore_ascii_case(&new)) {
        return Err(bad(C, format!("an export preset `{new}` already exists")));
    }
    let x =
        s.export_presets.iter_mut().find(|x| x.name.eq_ignore_ascii_case(&name)).ok_or_else(|| bad(C, format!("no user export preset `{name}`")))?;
    x.name = new;
    s.save_prefs()?;
    s.execute("export.presets", &json!({}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "export.importPresets",
            "Import Export Presets",
            [],
            None,
            "{paths: [file or folder], dryRun?: true|false (default false; any other value is refused, nothing read or written)}: .lcexport, Lightroom Classic export presets (.lrtemplate) and .zip bundles of these: format, quality, file-size limit, colour space, bit depth, sizing, sharpening, metadata, file naming, destination folder and subfolder; a name in use by a different preset (or a built-in) becomes `name (2)`, an identical preset is skipped; preset.import (Import Profiles & Presets…) routes these files here too → {imported: [{name, file, unmapped: [settings not carried over], params?, skipped?}], failed: [[file, reason]]} (a folder whose walk was cut at its limit, or had folders inside that could not be listed, gets a failed row for each, naming the folder; files in it that are not presets are skipped without a row)",
            always,
            import
        ),
        cmd!(
            "export.exportPresets",
            "Export Export Presets",
            [],
            None,
            "{path, names?: [user preset name] (default all user presets; anything but an array of text is refused)} → {path, count}; writes a .lcexport JSON file",
            always,
            export
        ),
        cmd!("export.renamePreset", "Rename Export Preset", [], None, "{name, newName}: a user preset → presets", always, rename),
    ]
}
