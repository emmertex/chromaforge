//! Batch rename: a file-name template applied to the selected photos, renaming the files on
//! disk (with their XMP sidecars) safely.
//!
//! Template tokens (shared with import renaming and export file naming): `{name}` (current name
//! without extension), `{num}` (the number at the end of the name: `IMG_0042` → `0042`), `{seq}` /
//! `{seq:3}` (sequence number, zero-padded to 3 digits), `{date}` / `{date:%Y%m%d}` (capture date;
//! `%Y %y %m %B %b %d %H %M %S`), `{folder}` (the original's folder name), `{camera}`, `{lens}`, `{iso}`,
//! `{rating}`, `{title}`, `{creator}`, `{ext}` (extension, without the dot), and the metadata fields
//! the library stores (`{caption}`, `{headline}`, `{category}`, `{keywords}`, `{copyright}`,
//! `{job_title}`, `{location}`, `{city}`, `{state}`, `{country}`, `{serial}`, `{alt_text}`,
//! `{extended_description}`, `{description_writer}`, `{shutter}`, `{aperture}`, `{focal}`; issue
//! #1584: freely usable metadata fields as file-name tags, for markers other apps don't use).
//! Unknown tokens stay as typed. Characters that aren't allowed in file names become `-`. The
//! original extension is always kept.
//!
//! Safety:
//! - a target that exists on disk, or that another photo in the batch gets, receives a `-1`, `-2`…
//!   suffix — no file is ever overwritten. So does a target whose XMP sidecar name holds another
//!   file's packet, and a raw and its companion JPEG take one suffix together. Whether an existing target is the photo itself (a
//!   change of letter case on a case-insensitive volume) is decided by file identity, not by
//!   comparing names, so on a case-sensitive volume `img_1.jpg` next to `IMG_1.JPG` is a collision
//!   (issue #95); moves never replace a file even if one appears after the check (hard link +
//!   unlink where the volume supports it);
//! - the moves happen before the catalog changes; if one fails, the ones already done are moved
//!   back and nothing is committed;
//! - the catalog op ([`Op::SetFile`]) is undoable: undo/redo move the files back and forth (see
//!   [`crate::Session::undo_step`]);
//! - virtual copies follow their master's file.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use lcc_catalog::dates::MONTHS;
use lcc_catalog::{Op, Photo, PhotoId, Source};
use lcc_layout::tokens::Code;
use serde::Serialize;

use crate::sidecar::SidecarNaming;
use crate::{EngineError, Result, Session};

/// One planned rename.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RenamePlan {
    pub id: u64,
    pub from: String,
    pub to: String,
    /// File sources: the old and new paths.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_path: Option<String>,
    /// The raw's companion JPEG (issue #1692) follows the rename, keeping its own extension:
    /// (old path, new path). The record is pointed at the new path in the same step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub companion: Option<(String, String)>,
    /// Why this photo has no free name (the search for one gave up); such a plan is never applied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

pub fn split_ext(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, ext),
        _ => (name, ""),
    }
}

/// The name of the folder a photo's original is in (`{folder}`): empty for a demo photo or a file with no folder.
///
/// Read on both separators: a library's paths are kept as the computer that imported them wrote them, and `Path` splits
/// only the separator of the computer it runs on (a `C:\Photos\Trip\a.jpg` on a Mac would have no folder at all).
pub fn folder_name(p: &Photo) -> String {
    match &p.source {
        Source::File { path } => {
            let mut parts = path.rsplit(['/', '\\']).filter(|s| !s.is_empty() && *s != ".");
            parts.next(); // the file's own name
            // `..` is no folder's name, and `C:` is a drive
            parts.next().filter(|f| *f != ".." && !f.ends_with(':')).map(str::to_string).unwrap_or_default()
        }
        Source::Demo { .. } => String::new(),
    }
}

/// A file or folder name every file system takes, from a name built out of a template and
/// metadata. The one rule for every name the app makes (export, Rename Photos, import folders,
/// Edit In): path separators, the characters Windows forbids (`: * ? " < > |`) and control
/// characters become `replacement`; leading and trailing dots and spaces go (a leading dot hides the
/// file on macOS and Linux, Windows drops trailing ones); a device name Windows reserves (`CON`,
/// `NUL`, `COM1`…, also before a dot) gets `replacement` after it so it names a file. Empty when
/// nothing is left; the caller chooses the fallback. (Issue #2140.)
pub fn portable_name(name: &str, replacement: char) -> String {
    let mapped: String = name
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { replacement } else { c })
        .collect();
    let mut s = mapped.trim_matches(|c: char| c == '.' || c.is_whitespace()).to_string();
    let device = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered =
        device.len() == 4 && (device.starts_with("COM") || device.starts_with("LPT")) && device.ends_with(|c: char| ('1'..='9').contains(&c));
    if matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered {
        s.insert(device.len(), replacement);
    }
    s
}

/// Most bytes one file or folder name may have: APFS, ext4 and NTFS all stop at 255, and a longer
/// name fails at write time with a bare "File name too long". (The path as a whole has limits too,
/// Windows' among them, which depend on the destination and aren't checked here.)
pub const MAX_NAME_BYTES: usize = 255;

/// Bytes a file's stem leaves free in [`MAX_NAME_BYTES`] for what is added after naming: a
/// collision number (`_2`… `-1000000`) and a sidecar's `.xmp`.
pub const NAME_SPARE_BYTES: usize = 16;

/// `name` cut to at most `max` bytes at a character boundary, with the dots and spaces the cut leaves
/// at the end dropped (a name can't end in one, [`portable_name`]); `true` when it was cut. The one
/// length rule for every name the app builds from a template.
pub fn cap_name_bytes(name: String, max: usize) -> (String, bool) {
    if name.len() <= max {
        return (name, false);
    }
    let mut n = max;
    while !name.is_char_boundary(n) {
        n -= 1;
    }
    let kept = name.get(..n).unwrap_or_default().trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    (kept.to_string(), true)
}

/// A file's stem cut so that `stem` + `.` + an extension of `ext_bytes` bytes + [`NAME_SPARE_BYTES`]
/// fit [`MAX_NAME_BYTES`] (an absurdly long extension still leaves [`NAME_SPARE_BYTES`] for the stem); `true` when it was cut.
pub fn cap_stem_bytes(stem: String, ext_bytes: usize) -> (String, bool) {
    let room = MAX_NAME_BYTES.saturating_sub(NAME_SPARE_BYTES).saturating_sub(ext_bytes.saturating_add(1)).max(NAME_SPARE_BYTES);
    cap_name_bytes(stem, room)
}

/// `text` with every character that would take it out of one path segment (or name an alternate stream or a
/// volume) replaced by `replacement`: the separators `/` and `\`, `:` and NUL. The one rule for text that comes from
/// outside and is joined into a path whole without going through [`portable_name`]: the extension of a catalog's
/// file name (Rename Photos and export) and a stored export subfolder. A name that is cleaned as a whole uses
/// [`portable_name`], which holds this set and more.
pub fn one_path_segment(text: &str, replacement: char) -> String {
    text.replace(['/', '\\', ':', '\0'], replacement.encode_utf8(&mut [0; 4]))
}

/// Rename Photos and import folder levels replace a forbidden character with `-`.
fn sanitize(s: &str) -> String {
    portable_name(s, '-')
}

/// `%Y%m%d`-style formatting of an ISO local time. `%B` / `%b` are the English month name
/// (`January` / `Jan`), the same in every interface language so folder names stay put; a month
/// that doesn't parse gives nothing.
fn format_date(iso: &str, fmt: &str) -> String {
    let part = |a: usize, b: usize| iso.get(a..b).unwrap_or("00").to_string();
    let month = iso.get(5..7).and_then(|m| m.parse::<usize>().ok()).and_then(|m| m.checked_sub(1)).and_then(|i| MONTHS.get(i)).copied().unwrap_or("");
    let mut out = String::new();
    let mut it = fmt.chars();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('Y') => out.push_str(&part(0, 4)),
            Some('y') => out.push_str(&part(2, 4)),
            Some('m') => out.push_str(&part(5, 7)),
            Some('B') => out.push_str(month),
            Some('b') => out.push_str(month.get(..3).unwrap_or(month)),
            Some('d') => out.push_str(&part(8, 10)),
            Some('H') => out.push_str(&part(11, 13)),
            Some('M') => out.push_str(&part(14, 16)),
            Some('S') => out.push_str(&part(17, 19)),
            Some('%') => out.push('%'),
            Some(o) => {
                out.push('%');
                out.push(o);
            }
            None => out.push('%'),
        }
    }
    out
}

/// One template token, for help texts and tag pickers. [`TOKENS`] is the single list every UI and
/// command description shows; a test checks that [`expand_tokens`] knows each of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct TokenHelp {
    /// The token as typed, e.g. `{seq:3}`.
    pub tag: &'static str,
    /// Other spellings with the same meaning.
    pub aliases: &'static [&'static str],
    pub meaning: &'static str,
}

/// Every template token, in the order the help shows them.
pub const TOKENS: &[TokenHelp] = &[
    TokenHelp { tag: "{name}", aliases: &["{filename}"], meaning: "Original file name without its extension" },
    TokenHelp { tag: "{num}", aliases: &[], meaning: "The number at the end of the original name (IMG_0042 → 0042)" },
    TokenHelp { tag: "{seq}", aliases: &["{n}"], meaning: "Sequence number, counting from the start number" },
    TokenHelp { tag: "{seq:3}", aliases: &["{n:3}"], meaning: "Sequence number zero-padded to N digits (1–9)" },
    TokenHelp { tag: "{date}", aliases: &[], meaning: "Capture date as YYYYMMDD" },
    TokenHelp { tag: "{date:%Y%m%d_%H%M%S}", aliases: &[], meaning: "Capture date and time in your own format (directives below)" },
    TokenHelp { tag: "{folder}", aliases: &[], meaning: "Name of the folder the original is in" },
    TokenHelp { tag: "{camera}", aliases: &[], meaning: "Camera make and model" },
    TokenHelp { tag: "{lens}", aliases: &[], meaning: "Lens" },
    TokenHelp { tag: "{iso}", aliases: &[], meaning: "ISO speed" },
    TokenHelp { tag: "{rating}", aliases: &[], meaning: "Star rating (0–5)" },
    TokenHelp { tag: "{title}", aliases: &[], meaning: "Title metadata" },
    TokenHelp { tag: "{creator}", aliases: &[], meaning: "Creator metadata" },
    TokenHelp { tag: "{caption}", aliases: &[], meaning: "Caption metadata" },
    TokenHelp { tag: "{headline}", aliases: &[], meaning: "Headline metadata" },
    TokenHelp { tag: "{category}", aliases: &[], meaning: "Category metadata" },
    TokenHelp { tag: "{keywords}", aliases: &[], meaning: "Keywords, separated by spaces" },
    TokenHelp { tag: "{copyright}", aliases: &[], meaning: "Copyright notice metadata" },
    TokenHelp { tag: "{job_title}", aliases: &[], meaning: "Creator's job title" },
    TokenHelp { tag: "{location}", aliases: &[], meaning: "Location (sublocation)" },
    TokenHelp { tag: "{city}", aliases: &[], meaning: "City" },
    TokenHelp { tag: "{state}", aliases: &[], meaning: "State or province" },
    TokenHelp { tag: "{country}", aliases: &[], meaning: "Country" },
    TokenHelp { tag: "{serial}", aliases: &[], meaning: "Camera body serial number" },
    TokenHelp { tag: "{alt_text}", aliases: &[], meaning: "Alt text (accessibility)" },
    TokenHelp { tag: "{extended_description}", aliases: &[], meaning: "Long description (accessibility)" },
    TokenHelp { tag: "{description_writer}", aliases: &[], meaning: "Caption writer metadata" },
    TokenHelp { tag: "{shutter}", aliases: &[], meaning: "Shutter speed (1/250)" },
    TokenHelp { tag: "{aperture}", aliases: &[], meaning: "f-number, number only (8, 2.8)" },
    TokenHelp { tag: "{focal}", aliases: &[], meaning: "Focal length (24mm)" },
    TokenHelp { tag: "{ext}", aliases: &[], meaning: "Original extension without the dot" },
    TokenHelp {
        tag: "{text:Couple initials}",
        aliases: &[],
        meaning: "Your own text, asked each time you rename or export (the label after : is the question)",
    },
];

/// Longest text typed for a `{text:…}` tag (characters).
pub const MAX_TEXT: usize = 120;

/// The labels of the `{text:Label}` tags in `template`, each once, in order.
pub fn text_labels(template: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        let Some(j) = rest[i..].find('}') else { break };
        let tok = &rest[i + 1..i + j];
        if let Some((name, label)) = tok.split_once(':')
            && name.trim().eq_ignore_ascii_case("text")
        {
            let label = label.trim().to_string();
            if !out.contains(&label) {
                out.push(label);
            }
        }
        rest = &rest[i + j + 1..];
    }
    out
}

/// `template` with each `{text:Label}` replaced by `texts[Label]` (trimmed, braces dropped, at most
/// [`MAX_TEXT`] characters); a label without a text gives nothing. The other tags stay for
/// [`expand_tokens`].
pub fn fill_texts(template: &str, texts: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        if out.len() >= MAX_EXPANDED_BYTES {
            return out;
        }
        push_capped(&mut out, &rest[..i]);
        let Some(j) = rest[i..].find('}') else {
            push_capped(&mut out, &rest[i..]);
            rest = "";
            break;
        };
        let tok = &rest[i + 1..i + j];
        match tok.split_once(':') {
            Some((name, label)) if name.trim().eq_ignore_ascii_case("text") => {
                let v = texts(label.trim()).unwrap_or_default();
                out.extend(v.trim().chars().filter(|c| !matches!(c, '{' | '}')).take(MAX_TEXT));
            }
            _ => out.push_str(&rest[i..i + j + 1]),
        }
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    out
}

/// The texts a command was given for a template's `{text:…}` tags (`texts: {label: text}`): every
/// label must have one, or the error names the missing ones.
pub fn texts_param(template: &str, texts: Option<&serde_json::Value>) -> std::result::Result<std::collections::BTreeMap<String, String>, String> {
    let labels = text_labels(template);
    let mut out = std::collections::BTreeMap::new();
    let given = texts.and_then(serde_json::Value::as_object);
    if texts.is_some_and(|t| !t.is_null() && !t.is_object()) {
        return Err("`texts` must be an object of label: text".into());
    }
    let mut missing = Vec::new();
    for l in labels {
        match given.and_then(|g| g.get(&l)).and_then(serde_json::Value::as_str).map(str::trim).filter(|v| !v.is_empty()) {
            Some(v) => {
                out.insert(l, v.to_string());
            }
            None => missing.push(l),
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "type the text for {} (texts: {{label: text}})",
            missing.iter().map(|l| format!("“{l}”")).collect::<Vec<_>>().join(", ")
        ));
    }
    Ok(out)
}

/// The `%` directives of `{date:…}`.
pub const DATE_DIRECTIVES: &[(&str, &str)] = &[
    ("%Y", "year, 4 digits"),
    ("%y", "year, 2 digits"),
    ("%m", "month 01–12"),
    ("%B", "month name (January)"),
    ("%b", "short month name (Jan)"),
    ("%d", "day 01–31"),
    ("%H", "hour 00–23"),
    ("%M", "minute"),
    ("%S", "second"),
    ("%%", "a literal %"),
];

/// How templates behave, one sentence each (shown under the token list).
pub const TEMPLATE_NOTES: &[&str] = &[
    "The original extension is always added; {ext} only puts it inside the name as well.",
    "A blank template keeps the original names.",
    "{date} is the capture time; a photo without one uses the time it was imported.",
    "Missing metadata ({camera}, {title}…) leaves an empty gap; a name that comes out empty keeps the original name.",
    "Unknown tags stay as typed, so check the preview for a {typo}.",
    "Characters not allowed in file names (/ \\ : * ? \" < > |) become -; an existing name gets -1, -2….",
];

/// Where a template is used. Rename Photos and import renaming share [`TOKENS`] and [`TEMPLATE_NOTES`]; export file
/// naming has the same tokens plus [`EXPORT_ONLY_TOKENS`], expands a bare `{seq}` to 3 digits, replaces forbidden
/// characters with `_` and numbers a taken name from `-2`, so its help, examples and unknown-tag check come from
/// here, not from the rename text (FX-225).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TemplateKind {
    /// Rename Photos, import renaming and import folders.
    Rename,
    /// The Export dialog's File Naming.
    Export,
}

/// Tokens only export file naming has: `{custom}` is the Export dialog's **Custom text**.
pub const EXPORT_ONLY_TOKENS: &[TokenHelp] =
    &[TokenHelp { tag: "{custom}", aliases: &[], meaning: "The Custom text field, as typed (up to 120 characters)" }];

/// How export file names behave, one sentence each (shown under the token list in the Export dialog).
pub const EXPORT_NOTES: &[&str] = &[
    "The format's extension is added (an Original export keeps its own); {ext} only puts the original one inside the name as well.",
    "A blank template keeps the original names.",
    "{date} is the capture time; a photo without one uses the time it was imported.",
    "Missing metadata ({camera}, {title}…) leaves an empty gap; a name that comes out empty keeps the original name.",
    "Unknown tags stay as typed, so check the preview for a {typo}.",
    "Characters not allowed in file names (/ \\ : * ? \" < > |) become _; a name over 255 bytes is cut.",
    "A tag for information that the export's metadata settings leave out of the file gives nothing.",
    "With If file exists set to Add number, a name already taken gets -2, -3….",
];

/// The `{custom}` token of an export template: `text` trimmed and cut to [`MAX_TEXT`] characters, used as typed (its own
/// braces aren't expanded again). The `extra` of [`expand_tokens_with`] for export file names, which the help's
/// examples use too.
pub fn custom_token(text: &str) -> impl Fn(&str, Option<&str>, &str) -> Option<String> {
    let custom: String = text.trim().chars().take(MAX_TEXT).collect();
    move |token, _, _| (token == "custom").then(|| custom.clone())
}

impl TemplateKind {
    /// Every token the template language has here, in the order the help shows them: [`TOKENS`], then the tokens only
    /// this place has (`{custom}` before the `{text:…}` tag, which stays last).
    pub fn tokens(self) -> Vec<TokenHelp> {
        let mut all = TOKENS.to_vec();
        if self == Self::Export {
            let at = all.iter().position(|t| t.tag.starts_with("{text:")).unwrap_or(all.len());
            all.splice(at..at, EXPORT_ONLY_TOKENS.iter().copied());
        }
        all
    }

    /// How templates behave here, one sentence each.
    pub fn notes(self) -> &'static [&'static str] {
        match self {
            Self::Rename => TEMPLATE_NOTES,
            Self::Export => EXPORT_NOTES,
        }
    }

    /// Digits of a bare `{seq}`.
    fn seq_width(self) -> usize {
        match self {
            Self::Rename => 1,
            Self::Export => 3,
        }
    }

    /// `tag` expanded for [`sample_photo`] (sequence number 1) as this place expands it: the help's example column.
    pub fn example(self, tag: &str) -> String {
        let filled = fill_texts(tag, &|_| Some("R+A".into()));
        match self {
            Self::Rename => expand_tokens(&filled, &sample_photo(), 1, self.seq_width()),
            Self::Export => expand_tokens_with(&filled, &sample_photo(), 1, self.seq_width(), &custom_token("Gallery")),
        }
    }

    /// The `{…}` tags in `template` that aren't tokens here (they stay as typed), for a warning.
    pub fn unknown_tokens(self, template: &str) -> Vec<String> {
        let p = sample_photo();
        let expand = |tag: &str| match self {
            Self::Rename => expand_tokens(tag, &p, 1, 1),
            Self::Export => expand_tokens_with(tag, &p, 1, 1, &custom_token("x")),
        };
        let mut out = Vec::new();
        for tag in template_tags(template) {
            if expand(tag) == tag && !out.iter().any(|t| t == tag) {
                out.push(tag.to_string());
            }
        }
        out
    }
}

/// The `{…}` tags of `template`, braces included, in order.
pub(crate) fn template_tags(template: &str) -> impl Iterator<Item = &str> {
    let mut rest = template;
    std::iter::from_fn(move || {
        let i = rest.find('{')?;
        let j = rest.get(i..)?.find('}')?;
        let tag = rest.get(i..=i + j)?;
        rest = rest.get(i + j + 1..)?;
        Some(tag)
    })
}

/// The tokens as one line (`{name} {num} {seq} …`), for compact hints.
pub fn token_summary() -> String {
    TOKENS.iter().map(|t| t.tag).collect::<Vec<_>>().join(" ")
}

/// A fixed photo the help's examples are computed from (`IMG_0042.CR3`, 14 Jan 2026 05:58:48).
pub fn sample_photo() -> Photo {
    let mut p =
        Photo::new(PhotoId(0), Source::File { path: "/Card/DCIM/IMG_0042.CR3".into() }, "IMG_0042.CR3", "CR3", 6000, 4000, "2026-01-20T10:00:00");
    p.captured = Some("2026-01-14T05:58:48".into());
    p.rating = 4;
    p.meta.camera = "Canon EOS R5".into();
    p.meta.lens = "RF24-70mm F2.8".into();
    p.meta.iso = Some(400);
    p.meta.title = "Harbour".into();
    p.meta.creator = "Ann Lee".into();
    p.meta.caption = "The ferry leaves at dawn.".into();
    p.meta.headline = "First light on the pier".into();
    p.meta.category = "TRA".into();
    p.meta.keywords = vec!["harbour".into(), "dawn".into()];
    p.meta.copyright = "© 2026 Ann Lee".into();
    p.meta.contact.job_title = "Photographer".into();
    p.meta.location = "South Pier".into();
    p.meta.city = "Fleetwood".into();
    p.meta.state = "Lancashire".into();
    p.meta.country = "England".into();
    p.meta.camera_serial = "0123456789".into();
    p.meta.alt_text = "A fishing boat at the pier at dawn".into();
    p.meta.extended_description = "A red-hulled fishing boat moored at South Pier, Fleetwood, in first light.".into();
    p.meta.description_writer = "A. Lee".into();
    p.meta.shutter = "1/250".into();
    p.meta.aperture = Some(8.0);
    p.meta.focal_mm = Some(24.0);
    p
}

/// The token as expanded for [`sample_photo`] (sequence number 1), for the help's example column.
pub fn token_example(tag: &str) -> String {
    TemplateKind::Rename.example(tag)
}

/// Why a folder template (`{date:%Y}/{date:%Y%m%d}`) can't be used, if it can't: it must be
/// relative (no leading `/` or `\`, drive letter or `~`) and have no `.` / `..` levels.
pub fn folder_template_error(template: &str) -> Option<String> {
    let t = template.trim();
    if t.is_empty() {
        return Some(lcc_brand::msgid("the folder template is empty").into());
    }
    let b = t.as_bytes();
    if t.starts_with(['/', '\\', '~']) || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') {
        return Some(lcc_brand::msgid("the folder template must be relative to the destination (no leading /, \\, ~ or drive)").into());
    }
    if t.split(['/', '\\']).any(|s| matches!(s.trim(), "." | "..")) {
        return Some(lcc_brand::msgid("the folder template may not contain . or .. folders").into());
    }
    None
}

/// The folders (relative to the destination) a folder template gives `p`: the template's own `/`
/// (or `\`) separate levels; each level's tokens are expanded and the result made a safe folder
/// name — a value can never add a level or climb out (`/`, `\`, `:`… become `-`, leading and
/// trailing dots are dropped). A level that comes out empty (missing metadata) is `unknown`; empty
/// levels in the template (`a//b`) are skipped. `{date}` is the capture time, else [`Photo::date`]'s
/// fallback (the import time). Check [`folder_template_error`] first; levels it rejects are skipped.
pub fn expand_folder(template: &str, p: &Photo, seq: usize) -> Vec<String> {
    template
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|s| !s.is_empty() && !matches!(*s, "." | ".."))
        .map(|s| {
            let v = cap_name_bytes(sanitize(&expand_tokens(s, p, seq, 1)), MAX_NAME_BYTES).0;
            if v.is_empty() { "unknown".to_string() } else { v }
        })
        .collect()
}

/// Whether `template` writes the sequence number (`{seq}`, `{n}`, with or without a width).
pub fn uses_seq(template: &str) -> bool {
    let p = Photo::new(lcc_catalog::PhotoId(0), lcc_catalog::Source::File { path: String::new() }, "", "", 0, 0, "");
    expand_tokens(template, &p, 1, 1) != expand_tokens(template, &p, 2, 1)
}

/// The `{…}` tags in `template` that aren't tokens (they stay as typed), for a warning
/// ([`TemplateKind::unknown_tokens`] for Rename Photos and import renaming).
pub fn unknown_tokens(template: &str) -> Vec<String> {
    TemplateKind::Rename.unknown_tokens(template)
}

/// Every token with its meaning and example, the date directives and the notes, as JSON (the
/// `photo.renameTokens` command).
pub fn token_help_json() -> serde_json::Value {
    let tokens: Vec<serde_json::Value> = TOKENS
        .iter()
        .map(|t| serde_json::json!({"tag": t.tag, "aliases": t.aliases, "meaning": t.meaning, "example": token_example(t.tag)}))
        .collect();
    let directives: Vec<serde_json::Value> = DATE_DIRECTIVES.iter().map(|(d, m)| serde_json::json!({"directive": d, "meaning": m})).collect();
    serde_json::json!({
        "tokens": tokens,
        "dateDirectives": directives,
        "notes": TEMPLATE_NOTES,
        "sample": "IMG_0042.CR3, captured 2026-01-14 05:58:48",
    })
}

/// The stem of a file whose template and original name both clean to nothing.
pub(crate) const FALLBACK_STEM: &str = "photo";

/// Expand `template` for `p` (sequence number `seq`) into a file name with `p`'s extension.
pub fn expand(template: &str, p: &Photo, seq: usize) -> String {
    let (stem, ext) = split_ext(&p.file_name);
    // a supplied catalog's file name may hold separators: the extension must not leave the folder
    let ext = one_path_segment(ext, '-');
    let ext = ext.as_str();
    let out = expand_tokens(template, p, seq, 1);
    let mut stem_out = sanitize(&out);
    if !ext.is_empty() {
        let (s_stem, s_ext) = split_ext(&stem_out);
        if s_ext.eq_ignore_ascii_case(ext) && !s_stem.is_empty() {
            stem_out = s_stem.to_string();
        }
    }
    if stem_out.is_empty() {
        stem_out = sanitize(stem);
    }
    // a name over the file system's limit fails at write time; the cut one is what the plan shows
    stem_out = cap_stem_bytes(stem_out, ext.len()).0;
    if stem_out.is_empty() {
        stem_out = FALLBACK_STEM.into();
    }
    if ext.is_empty() { stem_out } else { format!("{stem_out}.{ext}") }
}

/// Most bytes one expansion yields (far above any file name or overlay line). A token repeated many
/// times with a long metadata value would otherwise multiply into gigabytes; the result is cut here.
pub const MAX_EXPANDED_BYTES: usize = 1 << 20;

/// `s` appended to `out`, cut at a character boundary where `out` would pass [`MAX_EXPANDED_BYTES`].
fn push_capped(out: &mut String, s: &str) {
    let room = MAX_EXPANDED_BYTES.saturating_sub(out.len());
    let mut n = s.len().min(room);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    out.push_str(s.get(..n).unwrap_or_default());
}

/// The template's tokens replaced for `p` (no extension added, nothing sanitized). A bare `{seq}`
/// is zero-padded to `seq_width` digits.
pub fn expand_tokens(template: &str, p: &Photo, seq: usize, seq_width: usize) -> String {
    expand_tokens_with(template, p, seq, seq_width, &|_, _, _| None)
}

/// [`expand_tokens`] with more tokens: `extra(name, arg, tag)` (the name lower-cased, the text
/// after `:`, the whole tag without braces) answers a token first; `None` leaves it to the rename
/// tokens (and an unknown one stays as typed). Export adds `{custom}` this way.
pub fn expand_tokens_with(
    template: &str,
    p: &Photo,
    seq: usize,
    seq_width: usize,
    extra: &dyn Fn(&str, Option<&str>, &str) -> Option<String>,
) -> String {
    let (stem, ext) = split_ext(&p.file_name);
    let mut out = String::new();
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let Some(j) = rest[i..].find('}') else {
            out.push_str(&rest[i..]);
            rest = "";
            break;
        };
        let tok = &rest[i + 1..i + j];
        let (name, arg) = tok.split_once(':').map(|(a, b)| (a, Some(b))).unwrap_or((tok, None));
        let lower = name.trim().to_ascii_lowercase();
        let v = match extra(&lower, arg, tok) {
            Some(v) => v,
            // the codes and what they mean are `lcc_layout::tokens`'; here they are written so a file system takes them
            None => match Code::of(&lower) {
                Some(Code::Name | Code::Filename) => stem.to_string(),
                Some(Code::Number) => {
                    let digits = stem.chars().rev().take_while(char::is_ascii_digit).count();
                    stem[stem.len() - digits..].to_string()
                }
                Some(Code::Seq | Code::ShortSeq) => {
                    let w: usize = arg.and_then(|a| a.parse().ok()).unwrap_or(seq_width).min(9);
                    format!("{seq:0w$}")
                }
                // a year or a month alone (`1983`) names the start of its period
                Some(Code::Date) => format_date(&lcc_catalog::dates::capture_start(p.date()), arg.unwrap_or("%Y%m%d")),
                Some(Code::Folder) => folder_name(p),
                Some(Code::Camera) => p.meta.camera.clone(),
                Some(Code::Lens) => p.meta.lens.clone(),
                Some(Code::Iso) => p.meta.iso.map(|v| v.to_string()).unwrap_or_default(),
                Some(Code::Rating) => p.rating.to_string(),
                Some(Code::Title) => p.meta.title.clone(),
                Some(Code::Creator) => p.meta.creator.clone(),
                Some(Code::Caption) => p.meta.caption.clone(),
                Some(Code::Headline) => p.meta.headline.clone(),
                Some(Code::Category) => p.meta.category.clone(),
                Some(Code::Keywords) => p.meta.keywords.join(" "),
                Some(Code::Copyright) => p.meta.copyright.clone(),
                Some(Code::JobTitle) => p.meta.contact.job_title.clone(),
                Some(Code::Location) => p.meta.location.clone(),
                Some(Code::City) => p.meta.city.clone(),
                Some(Code::State) => p.meta.state.clone(),
                Some(Code::Country) => p.meta.country.clone(),
                Some(Code::Serial) => p.meta.camera_serial.clone(),
                Some(Code::AltText) => p.meta.alt_text.clone(),
                Some(Code::ExtendedDescription) => p.meta.extended_description.clone(),
                Some(Code::DescriptionWriter) => p.meta.description_writer.clone(),
                Some(Code::Shutter) => p.meta.shutter.trim().to_string(),
                // the number only: "f/2.8" would lose its slash in a file name
                Some(Code::Aperture) => {
                    p.meta.aperture.filter(|a| a.is_finite() && *a > 0.0).map(|a| format!("{a:.1}").replace(".0", "")).unwrap_or_default()
                }
                Some(Code::Focal) => p.meta.focal_mm.filter(|f| f.is_finite() && *f > 0.0).map(|f| format!("{f:.0}mm")).unwrap_or_default(),
                Some(Code::Ext) => ext.to_string(),
                // (a text not filled in by `fill_texts`: nothing)
                Some(Code::Text) if arg.is_some() => String::new(),
                // no code, or one that file names don't have (`{custom}` is export's, answered by `extra`)
                Some(Code::Exposure | Code::Dimensions | Code::Page | Code::Pages | Code::Sequence | Code::Total | Code::Custom | Code::Text)
                | None => format!("{{{tok}}}"),
            },
        };
        push_capped(&mut out, &v);
        rest = &rest[i + j + 1..];
    }
    push_capped(&mut out, rest);
    out
}

/// One sidecar name of `path`: by naming convention, spelled `.XMP` when `upper`. A move takes a
/// sidecar to the same spelling of its new path.
fn sidecar_name(path: &str, naming: SidecarNaming, upper: bool) -> PathBuf {
    let p = crate::sidecar::sidecar_path(path, naming);
    if upper { p.with_extension("XMP") } else { p }
}

/// Every sidecar that may belong to `path` (both naming conventions, `.xmp` and `.XMP`).
fn sidecars(path: &str) -> Vec<(PathBuf, SidecarNaming, bool)> {
    let mut v = Vec::new();
    for naming in [SidecarNaming::Stem, SidecarNaming::Full] {
        for upper in [true, false] {
            v.push((sidecar_name(path, naming, upper), naming, upper));
        }
    }
    v
}

/// Whether a folder listing holds `name`; `None` when an entry couldn't be read and the name was
/// not among the ones that could, so its absence isn't known.
fn lists(entries: impl Iterator<Item = std::io::Result<std::ffi::OsString>>, name: &std::ffi::OsStr) -> Option<bool> {
    let mut unread = false;
    for entry in entries {
        match entry {
            Ok(found) if found == name => return Some(true),
            Ok(_) => {}
            Err(_) => unread = true,
        }
    }
    (!unread).then_some(false)
}

/// The file-system primitives renaming uses. [`RealFs`] is the disk; tests substitute a model of
/// a case-insensitive or case-sensitive volume (and inject failures).
pub(crate) trait MoveFs {
    /// Something (file, folder, link) answers to `p`.
    fn exists(&self, p: &Path) -> bool;
    fn is_file(&self, p: &Path) -> bool;
    /// `a` and `b` name the same file (e.g. `IMG.JPG` and `img.jpg` on a case-insensitive
    /// volume). Decided by file identity, never by comparing names: on a case-sensitive volume
    /// they are two different photos. When in doubt: `false`.
    fn same_file(&self, a: &Path, b: &Path) -> bool;
    /// Rename `a` to `b`, failing (never replacing) when `b` exists.
    fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()>;
    /// Copy `a` to a new file `b` (an independent copy, never a link), failing when `b` exists.
    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()>;
    fn remove_file(&self, p: &Path) -> std::io::Result<()>;
    /// Another photo file beside the stem-named sidecar `sidecar` that shares its stem (e.g.
    /// `IMG_1.JPG` for `IMG_1.xmp`), which still uses that sidecar.
    fn stem_sibling(&self, sidecar: &Path) -> Option<String>;
    /// Whether the stem sidecar beside the photo file `photo` is a raw's there and not its own
    /// ([`crate::sidecar_owner::raw_owns_instead`]). A folder that can't be listed: no.
    fn stem_is_a_raws(&self, photo: &Path) -> bool {
        let (Some(dir), Some(name)) = (photo.parent(), photo.file_name()) else { return false };
        let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        let Some(names) = self.list_dir(dir, MAX_STEM_LISTING) else { return false };
        let names: Vec<String> = names.iter().map(|n| n.to_string_lossy().into_owned()).collect();
        crate::sidecar_owner::raw_owns_instead(&name.to_string_lossy(), &names)
    }
    /// The folder lists an entry spelled exactly like `p` (letter case included). On a
    /// case-insensitive volume `a.XMP` "exists" when only `a.xmp` is there; this tells the two
    /// apart. When the folder can't be listed: `true`, so nothing is skipped.
    fn listed(&self, p: &Path) -> bool {
        let (Some(dir), Some(name)) = (p.parent(), p.file_name()) else { return true };
        let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        match std::fs::read_dir(dir) {
            Ok(entries) => lists(entries.map(|e| e.map(|e| e.file_name())), name).unwrap_or(true),
            Err(_) => true,
        }
    }
    /// The names in folder `dir`, or `None` when it can't be listed or holds more than `budget`
    /// entries (it stops reading at that many, so a huge folder is never collected).
    fn list_dir(&self, dir: &Path, budget: usize) -> Option<Vec<std::ffi::OsString>> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(dir).ok()? {
            if names.len() >= budget {
                return None;
            }
            names.push(entry.ok()?.file_name());
        }
        Some(names)
    }
    /// The sidecar `sidecar`, which a move is about to take to the new name of its photo, is copied instead of moved
    /// when this says so: a step being undone or redone is told (by the history entry) that the step it reverses dropped
    /// a source sidecar beside this one, a packet that was already there and may be another file's, so moving it would
    /// not put the world back as it was.
    fn keeps(&self, _sidecar: &Path) -> bool {
        false
    }
    /// A move dropped its source sidecar `source` because the destination `kept` already held the very same packet.
    /// [`ListedSources`] records those a batch did not make itself.
    fn retired(&self, _source: &Path, _kept: &Path) {}
    /// Content observed in a packet, independent of its pathname or inode. Model volumes
    /// override this; disk implementations stream a bounded buffer without retaining the XML.
    fn packet_version(&self, path: &Path) -> std::io::Result<PacketVersion> {
        use std::io::Read;
        let mut file = std::fs::File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::other(format!("{} is not a regular file", path.display())));
        }
        let mut hash = lcc_preview::Hasher128::new();
        let mut len = 0u64;
        let mut buffer = [0u8; 16 * 1024];
        loop {
            let n = match file.read(&mut buffer) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                result => result?,
            };
            if n == 0 {
                return Ok(PacketVersion { len, hash: hash.finish() });
            }
            let bytes = buffer.get(..n).ok_or_else(|| std::io::Error::other("invalid sidecar read length"))?;
            len = len.checked_add(n as u64).ok_or_else(|| std::io::Error::other("sidecar is too large"))?;
            hash.update(bytes);
        }
    }
}

/// The real file system.
pub(crate) struct RealFs;

impl MoveFs for RealFs {
    fn exists(&self, p: &Path) -> bool {
        std::fs::symlink_metadata(p).is_ok()
    }

    fn is_file(&self, p: &Path) -> bool {
        p.is_file()
    }

    fn same_file(&self, a: &Path, b: &Path) -> bool {
        if a == b {
            return true;
        }
        let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else { return false };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ma.dev() == mb.dev() && ma.ino() == mb.ino()
        }
        #[cfg(not(unix))]
        {
            // no stable file id in std here: `a` and `b` are one file under two spellings when
            // they look alike and the folder doesn't list both (on a case-sensitive folder
            // holding both `IMG.JPG` and `img.jpg`, both entries are listed). Either may be the
            // listed one: the answer must not depend on the argument order.
            let (Some(dir), Some(name_a), Some(name_b)) = (b.parent(), a.file_name(), b.file_name()) else { return false };
            let respelled = name_a.to_string_lossy().to_lowercase() == name_b.to_string_lossy().to_lowercase();
            if !respelled || a.parent() != Some(dir) || ma.len() != mb.len() || ma.modified().ok() != mb.modified().ok() {
                return false;
            }
            let Ok(entries) = std::fs::read_dir(dir) else { return false };
            let (mut listed_a, mut listed_b) = (false, false);
            for e in entries.flatten() {
                let name = e.file_name();
                listed_a |= name == name_a;
                listed_b |= name == name_b;
            }
            !(listed_a && listed_b)
        }
    }

    fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        if self.exists(b) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} already exists", b.display())));
        }
        // A hard link fails when `b` exists — even if it appeared since the check above — so
        // nothing is ever replaced. Volumes without hard links (FAT, some network shares) fall back
        // to a plain rename after the check.
        match std::fs::hard_link(a, b) {
            Ok(()) => std::fs::remove_file(a).inspect_err(|_| {
                // both names are the same file: dropping the new one loses nothing
                let _ = std::fs::remove_file(b);
            }),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(e),
            Err(_) => std::fs::rename(a, b)
                .or_else(|e| if e.kind() == std::io::ErrorKind::CrossesDevices { move_across_volumes(self, a, b) } else { Err(e) }),
        }
    }

    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        if self.exists(b) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} already exists", b.display())));
        }
        // Streamed in 1 MiB writes (a large raw or video is never read into memory whole, and a
        // network share isn't asked once per 8 KiB, upstream issue #3561), into a hidden name
        // beside `b` that only takes `b`'s name once complete: a share that drops mid-copy, so
        // the partial file can't be removed either, leaves no truncated file under the photo's
        // name for a retry to take for the photo.
        let name = b.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        // a free name: one left by a copy the share cut off (it couldn't be removed then) doesn't
        // block the next
        let partial = (0..1000u32)
            .map(|k| b.with_file_name(format!(".{name}.lc-partial-{}-{k}", std::process::id())))
            .find(|p| !self.exists(p))
            .ok_or_else(|| std::io::Error::other(format!("no free temporary name beside {}", b.display())))?;
        // a sidecar found beside the photo by its name is copied only when it is a plain file: a
        // link there would have its target's contents copied into a new, readable file (upstream #3677)
        let checked = std::fs::symlink_metadata(a)?;
        if !checked.is_file() {
            return Err(std::io::Error::other(format!("{} is not a regular file", a.display())));
        }
        let copied = (|| {
            let mut from = open_regular(a, &checked)?;
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&partial)?;
            crate::import_move::copy_in_chunks(&mut from, &mut f)?;
            lcc_catalog::safe_file::sync_file(&f, false)
        })();
        let placed = copied.and_then(|()| self.rename_no_replace(&partial, b));
        if placed.is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        placed
    }

    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        std::fs::remove_file(p)
    }

    fn listed(&self, p: &Path) -> bool {
        let (Some(dir), Some(name)) = (p.parent(), p.file_name()) else { return self.is_file(p) };
        let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        match std::fs::read_dir(dir) {
            Ok(entries) => self.is_file(p) && lists(entries.map(|e| e.map(|e| e.file_name())), name).unwrap_or(true),
            Err(_) => self.is_file(p),
        }
    }

    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        crate::import_move::sibling_photo(sidecar)
    }
}

/// Move `a` to `b` on another volume: copy (never replacing), compare the copy with the original
/// byte for byte, and only then remove the original. A copy that doesn't match is removed.
/// Opens `a` for reading and checks the open handle is the regular file `checked` (the
/// `symlink_metadata` of `a` taken before): the path check alone can be outrun by a swap for a
/// link, whose target the open would follow.
fn open_regular(a: &Path, checked: &std::fs::Metadata) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // FILE_FLAG_OPEN_REPARSE_POINT: a symbolic link is opened itself, and then refused below
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x0020_0000);
    let file = options.open(a)?;
    let opened = file.metadata()?;
    #[cfg(unix)]
    let same = {
        use std::os::unix::fs::MetadataExt;
        (opened.dev(), opened.ino()) == (checked.dev(), checked.ino())
    };
    #[cfg(not(unix))]
    let same = {
        let _ = checked;
        true
    };
    if !opened.is_file() || !same {
        return Err(std::io::Error::other(format!("{} is not a regular file", a.display())));
    }
    Ok(file)
}

fn move_across_volumes(fs: &RealFs, a: &Path, b: &Path) -> std::io::Result<()> {
    fs.copy_no_replace(a, b)?;
    check_copy(same_contents(a, b), b, |p| std::fs::remove_file(p))?;
    // the copy's name in its folder must be on disk before the original goes (issue #1501)
    // (a bare file name's folder is the current one, as `MoveFs::listed` has it)
    if let Some(dir) = b.parent()
        && let Err(e) = crate::import_move::sync_dir(if dir.as_os_str().is_empty() { Path::new(".") } else { dir })
    {
        // (a copy that can't be removed either is named, as it may stay beside the original)
        let message = match std::fs::remove_file(b) {
            Ok(()) => format!("could not make {} durable ({e}); the original was kept", b.display()),
            Err(cleanup) => format!(
                "could not make {} durable ({e}); the original was kept, and the copy could not be removed ({cleanup}), so it may remain there",
                b.display()
            ),
        };
        return Err(std::io::Error::other(message));
    }
    std::fs::remove_file(a).inspect_err(|_| {
        // the original stays: drop the copy so the file isn't in two places
        let _ = std::fs::remove_file(b);
    })
}

/// What the comparison of the copy at `b` with its original says: `Ok` when they match. Otherwise
/// the copy is removed with `remove`, and one that can't be is named.
fn check_copy(compared: std::io::Result<bool>, b: &Path, remove: impl FnOnce(&Path) -> std::io::Result<()>) -> std::io::Result<()> {
    let why = match compared {
        Ok(true) => return Ok(()),
        Ok(false) => format!("the copy at {} did not match the original", b.display()),
        Err(e) => format!("could not compare the copy at {} with the original ({e})", b.display()),
    };
    Err(std::io::Error::other(match remove(b) {
        Ok(()) => format!("{why}; the original was kept"),
        Err(cleanup) => format!("{why}; the original was kept, and the copy could not be removed ({cleanup}), so it may remain there"),
    }))
}

/// Whether files `a` and `b` hold the same bytes: lengths first, then 1 MiB chunks at a time, so
/// a large raw or video is never read into memory whole.
fn same_contents(a: &Path, b: &Path) -> std::io::Result<bool> {
    const CHUNK: usize = 1 << 20;
    let (mut fa, mut fb) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(false);
    }
    let (mut ba, mut bb) = (vec![0u8; CHUNK], vec![0u8; CHUNK]);
    loop {
        let n = read_full(&mut fa, &mut ba)?;
        let m = read_full(&mut fb, &mut bb)?;
        if n != m || ba.get(..n) != bb.get(..m) {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

/// Fill `buf` from `r` as far as the file goes; the number of bytes read (less than the buffer
/// only at the end of the file).
fn read_full(r: &mut impl std::io::Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while let Some(rest) = buf.get_mut(filled..).filter(|r| !r.is_empty()) {
        match r.read(rest) {
            Ok(0) => break,
            Ok(k) => filled = filled.saturating_add(k),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// `from` → `to` differs only in letter case and `to` is that very file (a case-insensitive
/// volume): the rename must go through a temporary name.
fn is_respelling(fs: &dyn MoveFs, from: &Path, to: &Path) -> bool {
    from != to && folded_path(&from.to_string_lossy()) == folded_path(&to.to_string_lossy()) && fs.exists(to) && fs.same_file(from, to)
}

/// `path` as the one key every path comparison in rename uses ([`crate::sidecar_owner::path_key`]).
fn folded_path(path: &str) -> String {
    crate::sidecar_owner::path_key(path)
}

/// Rename `a` to `b` without ever replacing a file; a change of letter case only goes through a
/// unique temporary name so case-insensitive volumes see a real change.
fn move_one(fs: &dyn MoveFs, a: &Path, b: &Path) -> std::io::Result<()> {
    if !is_respelling(fs, a, b) {
        return fs.rename_no_replace(a, b);
    }
    let tmp = (0..1000u32)
        .map(|k| a.with_file_name(format!(".lc-rename-{}-{k}", std::process::id())))
        .find(|t| !fs.exists(t))
        .ok_or_else(|| std::io::Error::other("no free temporary name"))?;
    fs.rename_no_replace(a, &tmp)?;
    fs.rename_no_replace(&tmp, b).map_err(|e| match fs.rename_no_replace(&tmp, a) {
        Ok(()) => e,
        Err(e2) => std::io::Error::other(format!("{e}; it could not be given its old name back either ({e2}): it is now {}", tmp.display())),
    })
}

/// An unfinished sidecar operation. Keep its exact paths and any recorded copy requirement: the photo may
/// already have followed its new path, so a retry cannot infer this work from the catalog.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SidecarMove {
    pub from: PathBuf,
    pub to: PathBuf,
    copied: bool,
    /// Observed packets in the partial move, including the separated source. Absent planned
    /// destinations are never owned; a completed repair advances these observations.
    companions: Vec<RetainedPacket>,
}

/// A content version, not an assertion that a pathname still names the same packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PacketVersion {
    len: u64,
    hash: lcc_preview::Hash128,
}

impl PacketVersion {
    fn of(bytes: &[u8]) -> Self {
        Self { len: bytes.len() as u64, hash: lcc_preview::hash_bytes(bytes) }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct RetainedPacket {
    path: PathBuf,
    // An unreadable observation remains untrusted even if a later read succeeds.
    version: Option<PacketVersion>,
}

impl RetainedPacket {
    fn validate(&self, fs: &dyn MoveFs) -> std::result::Result<(), String> {
        if self.version.is_none() {
            return Err(format!("can't verify retained XMP {}: its content was unreadable when the partial move was recorded", self.path.display()));
        }
        let current = fs.packet_version(&self.path).map_err(|e| format!("can't verify retained XMP {}: {e}", self.path.display()))?;
        if self.version != Some(current) {
            return Err(format!(
                "retained XMP {} changed since the partial move; packet ownership must be resolved before retrying",
                self.path.display()
            ));
        }
        Ok(())
    }
}

/// Advance only packets whose operation actually succeeded. A copy retains its original;
/// a move retires vanished source aliases and adds the observed destination.
fn advance_packets(packets: &mut Vec<RetainedPacket>, aliases: &[PathBuf], to: &Path, copied: bool, fs: &dyn MoveFs) {
    let Some(mut packet) = packets.iter().find(|p| aliases.contains(&p.path)).cloned() else { return };
    if !copied {
        packets.retain(|p| !aliases.contains(&p.path) || fs.is_file(&p.path));
    }
    packet.path = to.to_path_buf();
    if !packets.iter().any(|p| p.path == packet.path) {
        packets.push(packet);
    }
}

fn packet_aliases(packets: &[RetainedPacket], fs: &dyn MoveFs, from: &Path) -> Vec<PathBuf> {
    packets.iter().filter(|p| p.path == from || fs.same_file(&p.path, from)).map(|p| p.path.clone()).collect()
}

impl SidecarMove {
    fn validate_packets(&self, fs: &dyn MoveFs) -> std::result::Result<(), String> {
        for packet in &self.companions {
            packet.validate(fs)?;
        }
        Ok(())
    }

    /// Validate a queued retry and return the copy decision for this physical operation.
    fn validate_repair(&self, fs: &dyn MoveFs) -> std::result::Result<bool, String> {
        self.validate_packets(fs)?;
        let respelling = is_respelling(fs, &self.from, &self.to);
        // Batch rollback may have restored another photo using this source packet.
        let copied = self.copied || (!respelling && fs.stem_sibling(&self.from).is_some());
        if fs.exists(&self.to) && (copied || !respelling) && !self.already_there(fs) {
            return Err(format!("{} already exists while repairing {} → {}", self.to.display(), self.from.display(), self.to.display()));
        }
        Ok(copied)
    }

    /// The destination is another file already holding this very packet: the copy made there for
    /// a file that shared it (a raw moved first, its companion JPEG now). Moving it then only
    /// drops the source, and copying it does nothing. Never for a change of letter case alone:
    /// the two may be one file that [`MoveFs::same_file`] couldn't vouch for, and dropping the
    /// source would then drop the only packet.
    fn already_there(&self, fs: &dyn MoveFs) -> bool {
        folded_path(&self.from.to_string_lossy()) != folded_path(&self.to.to_string_lossy())
            && fs.is_file(&self.to)
            && !fs.same_file(&self.from, &self.to)
            && same_packet(fs, &self.from, &self.to)
    }

    fn needed(&self, fs: &dyn MoveFs) -> bool {
        if !fs.is_file(&self.from) {
            return false;
        }
        if self.already_there(fs) {
            return !self.copied;
        }
        !(fs.exists(&self.to) && (self.copied || !is_respelling(fs, &self.from, &self.to)))
    }

    fn touches(&self, fs: &dyn MoveFs, path: &Path) -> bool {
        let same_path = |endpoint: &Path| {
            endpoint == path
                || fs.same_file(endpoint, path)
                || (endpoint.file_name() == path.file_name()
                    && endpoint.parent().zip(path.parent()).is_some_and(|(a, b)| a == b || fs.same_file(a, b)))
        };
        same_path(&self.from) || same_path(&self.to)
    }

    fn apply(&self, fs: &dyn MoveFs) -> std::io::Result<()> {
        if self.already_there(fs) {
            return if self.copied { Ok(()) } else { fs.remove_file(&self.from) };
        }
        if self.copied { fs.copy_no_replace(&self.from, &self.to) } else { move_one(fs, &self.from, &self.to) }
    }
}

/// Whether `a` and `b` were both read and hold the same bytes.
fn same_packet(fs: &dyn MoveFs, a: &Path, b: &Path) -> bool {
    matches!((fs.packet_version(a), fs.packet_version(b)), (Ok(a), Ok(b)) if a == b)
}

/// Complete known unfinished sidecars before moving any more photos. Completed operations
/// leave the queue; a failure retains that operation and the rest, without replacing a file.
pub(crate) fn retry_sidecars(fs: &dyn MoveFs, pending: &mut Vec<SidecarMove>) -> std::result::Result<(), String> {
    validate_sidecars(fs, pending)?;
    while !pending.is_empty() {
        apply_repair(fs, pending, 0)?;
    }
    Ok(())
}

/// Preflight a detached history entry before global queues are allowed to retire. The
/// caller can validate without mutating it; retry revalidates before each physical operation.
pub(crate) fn validate_sidecars(fs: &dyn MoveFs, pending: &[SidecarMove]) -> std::result::Result<(), String> {
    for repair in pending {
        repair.validate_repair(fs)?;
    }
    Ok(())
}

/// Finish one operation and transfer its observed content to the remaining repairs. Do not
/// infer ownership by reading an occupied destination or by retaining a planned pathname.
fn apply_repair(fs: &dyn MoveFs, pending: &mut Vec<SidecarMove>, i: usize) -> std::result::Result<(), String> {
    let Some(mut repair) = pending.get(i).cloned() else { return Ok(()) };
    repair.copied = repair.validate_repair(fs)?;
    let aliases = packet_aliases(&repair.companions, fs, &repair.from);
    repair.apply(fs).map_err(|e| format!("rename {} → {}: {e}", repair.from.display(), repair.to.display()))?;
    for remaining in pending.iter_mut() {
        advance_packets(&mut remaining.companions, &aliases, &repair.to, repair.copied, fs);
    }
    pending.remove(i);
    Ok(())
}

/// Repair only operations that affect a sidecar being saved. Unrelated unavailable originals
/// must not block healthy metadata saves. Completed repairs retire; failures stay queued.
pub(crate) fn retry_sidecars_for_paths(fs: &dyn MoveFs, pending: &mut Vec<SidecarMove>, paths: &[PathBuf]) -> std::result::Result<(), String> {
    for repair in pending.iter().filter(|m| paths.iter().any(|path| m.touches(fs, path))) {
        repair.validate_repair(fs)?;
    }
    let mut i = 0;
    while let Some(m) = pending.get(i) {
        if paths.iter().any(|path| m.touches(fs, path)) {
            // Path/alias equality only locates an observation; validation above proves its
            // content. A newly occupied, previously absent peer destination is a collision.
            if let Some(path) = paths.iter().find(|path| {
                fs.exists(path)
                    && !fs.same_file(path, &m.from)
                    && !fs.same_file(path, &m.to)
                    && !m.companions.iter().any(|known| fs.same_file(path, &known.path))
            }) {
                return Err(format!("{} already exists while repairing {} → {}", path.display(), m.from.display(), m.to.display()));
            }
            apply_repair(fs, pending, i)?;
        } else {
            i += 1;
        }
    }
    Ok(())
}

/// Every record came from an actual packet observed before this move. Successful physical
/// operations have already advanced its path; missing planned destinations are not recorded.
fn note_companions(pending: &mut [SidecarMove], packets: Vec<RetainedPacket>) {
    for repair in pending {
        repair.companions.clone_from(&packets);
    }
}

/// Why [`move_file`] failed, and what it left behind.
#[derive(Clone, Debug, PartialEq)]
pub struct MoveError {
    /// What went wrong, including every step that could not be undone and where that file is now.
    pub message: String,
    /// The file itself ended up at the new path: it moved, a sidecar didn't, and moving the file
    /// back failed too. Its sidecars that did move stay with it.
    pub moved: bool,
    pub(crate) pending_sidecars: Vec<SidecarMove>,
}

impl std::fmt::Display for MoveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// The most names of a folder looked through for the raw a stem sidecar may belong to.
const MAX_STEM_LISTING: usize = 1_000_000;

/// Move `from` to `to` (never over an existing file) together with its sidecars. On error the
/// moves are undone; whatever can't be undone is named in the error (see [`MoveError`]).
pub fn move_file(from: &str, to: &str) -> std::result::Result<(), MoveError> {
    move_file_with(&RealFs, from, to)
}

/// [`move_file`] on the file system `fs`.
pub(crate) fn move_file_with(fs: &dyn MoveFs, from: &str, to: &str) -> std::result::Result<(), MoveError> {
    if Path::new(from) == Path::new(to) {
        return Ok(());
    }
    let fail = |message: String| MoveError { message, moved: false, pending_sidecars: Vec::new() };
    let (f, t) = (Path::new(from), Path::new(to));
    // `to` may be this very file spelled differently (case-insensitive volume); any other file
    // there — e.g. `img.jpg` next to `IMG.JPG` on a case-sensitive volume — is never replaced
    if fs.exists(t) && !is_respelling(fs, f, t) {
        return Err(fail(format!("{to} already exists")));
    }
    // An upper-case `.XMP` spelling that only answers through a case-insensitive volume is the
    // lower-case sidecar: track and move it under its own name, so `a.xmp` doesn't become `b.XMP`.
    let present = |(sc, _, upper): &(PathBuf, SidecarNaming, bool)| fs.is_file(sc) && (!*upper || fs.listed(sc));
    let mut packets: Vec<RetainedPacket> =
        sidecars(from).into_iter().filter(present).map(|(path, _, _)| RetainedPacket { version: fs.packet_version(&path).ok(), path }).collect();
    move_one(fs, f, t).map_err(|e| fail(format!("rename {from}: {e}")))?;
    // what was done, and whether it only dropped a source its destination already held
    let mut done: Vec<(SidecarMove, bool)> = Vec::new();
    let mut remaining = sidecars(from).into_iter().filter(present).filter_map(|(sc, naming, upper)| {
        let dst = sidecar_name(to, naming, upper);
        // A stem sidecar another photo still uses is copied, not taken away (issue #92); so is one the history says
        // the step being reversed dropped a source beside ([`MoveFs::keeps`]).
        let shared = naming == SidecarNaming::Stem && fs.stem_sibling(&sc).is_some();
        // ... except a raw's, which is not this file's to carry: the copy would be read as its own under the new name
        if shared && fs.stem_is_a_raws(Path::new(from)) {
            return None;
        }
        let copied = shared || fs.keeps(&sc);
        Some(SidecarMove { from: sc, to: dst, copied, companions: Vec::new() })
    });
    while let Some(m) = remaining.next() {
        if !m.needed(fs) {
            continue; // never overwrite: the old sidecar stays where it was
        }
        let aliases = packet_aliases(&packets, fs, &m.from);
        let dropped = !m.copied && m.already_there(fs);
        if let Err(e) = m.apply(fs) {
            let mut message = format!("rename {}: {e}", m.from.display());
            // The file first: if it can't go back, sidecars that moved stay with it.
            if let Err(e) = move_one(fs, t, f) {
                message.push_str(&format!("; {from} could not be moved back ({e}): it is now {to}"));
                if !done.is_empty() {
                    let names: Vec<String> = done.iter().map(|(m, _)| m.to.display().to_string()).collect();
                    message.push_str(&format!(" with its sidecar {}", names.join(", ")));
                }
                let mut pending_sidecars = vec![m];
                for m in remaining.filter(|m| m.needed(fs)) {
                    // The two case spellings can name one file. Keep one operation for
                    // those aliases, while retaining distinct sidecars on sensitive volumes.
                    let alias = pending_sidecars.iter().any(|p| {
                        folded_path(&p.from.to_string_lossy()) == folded_path(&m.from.to_string_lossy())
                            && folded_path(&p.to.to_string_lossy()) == folded_path(&m.to.to_string_lossy())
                            && fs.same_file(&p.from, &m.from)
                    });
                    if !alias {
                        pending_sidecars.push(m);
                    }
                }
                note_companions(&mut pending_sidecars, packets);
                return Err(MoveError { message, moved: true, pending_sidecars });
            }
            let mut pending_sidecars = Vec::new();
            for (m, dropped) in done.iter().rev() {
                if *dropped {
                    // the destination held it before this move: put the source back beside it
                    let aliases = packet_aliases(&packets, fs, &m.to);
                    if let Err(e) = fs.copy_no_replace(&m.to, &m.from) {
                        message.push_str(&format!("; sidecar {} could not be put back ({e}): its packet is at {}", m.from.display(), m.to.display()));
                        pending_sidecars.push(SidecarMove { from: m.to.clone(), to: m.from.clone(), copied: true, companions: Vec::new() });
                    } else {
                        advance_packets(&mut packets, &aliases, &m.from, true, fs);
                    }
                } else if m.copied {
                    // The original is still there: a leftover copy loses nothing, but is named.
                    match fs.remove_file(&m.to) {
                        Ok(()) => packets.retain(|p| p.path != m.to),
                        Err(e) => message.push_str(&format!("; the sidecar copy {} could not be removed ({e}), so it remains there", m.to.display())),
                    }
                } else {
                    let aliases = packet_aliases(&packets, fs, &m.to);
                    if let Err(e) = move_one(fs, &m.to, &m.from) {
                        message.push_str(&format!("; sidecar {} could not be moved back ({e}): it is now {}", m.from.display(), m.to.display()));
                        pending_sidecars.push(SidecarMove { from: m.to.clone(), to: m.from.clone(), copied: false, companions: Vec::new() });
                    } else {
                        advance_packets(&mut packets, &aliases, &m.from, false, fs);
                    }
                }
            }
            note_companions(&mut pending_sidecars, packets);
            return Err(MoveError { message, moved: false, pending_sidecars });
        }
        advance_packets(&mut packets, &aliases, &m.to, m.copied, fs);
        if dropped {
            fs.retired(&m.from, &m.to);
        }
        done.push((m, dropped));
    }
    Ok(())
}

/// What a failed batch of moves ([`move_all`]) left behind.
#[derive(Debug)]
pub(crate) struct BatchMoveError {
    /// The first failure and every move that could not be undone.
    pub message: String,
    /// Moves that stayed done, (from, to): those files are at `to` now.
    pub stuck: Vec<(String, String)>,
    /// Sidecars still separated from the path where their photo ended up, in either direction.
    pub pending_sidecars: Vec<SidecarMove>,
}

/// A folder with this many photos leaving it is listed once, and its photos' sidecars are looked
/// for in that listing: asking the disk for four names per photo costs a round trip each on a
/// network share, found or not. Fewer photos are probed one by one.
const LIST_FOLDER_AT: usize = 8;

/// Directory entries the folder listings of one move may collect in all; a folder past what is
/// left of it isn't listed, and its photos are probed one by one.
const LIST_ENTRIES_AT_MOST: usize = 1_000_000;

/// `inner`, with the question "is this sidecar a file?" answered from one listing of each folder
/// that many photos leave ([`LIST_FOLDER_AT`]), where the listing can vouch for a "no": the folder
/// was listed whole, its names are all ASCII, and the name is a plain one
/// ([`crate::sync::plain_name`], no device names). A name the listing holds (in any case), a folder
/// not listed whole, and every other question go to `inner` as before. A sidecar a move or copy
/// brings into a listed folder is added to its names.
pub(crate) struct ListedSources<'a> {
    inner: &'a dyn MoveFs,
    /// folder → the `.xmp` names in it, lower-cased.
    folders: std::cell::RefCell<HashMap<PathBuf, HashSet<String>>>,
    /// Sidecars to copy rather than move ([`MoveFs::keeps`]), by [`crate::sidecar_owner::path_key`]: those the history
    /// entry named, and while a failed batch is undone those it retired itself.
    keep: std::cell::RefCell<HashSet<String>>,
    /// Where a file arrived in this batch (path keys): a packet the batch itself copied there was not another file's.
    made: std::cell::RefCell<HashSet<String>>,
    /// The destination sidecars the batch found already holding the source's packet, and so dropped the source.
    retired: std::cell::RefCell<Vec<PathBuf>>,
}

impl<'a> ListedSources<'a> {
    pub(crate) fn new(inner: &'a dyn MoveFs, moves: &[(String, String)]) -> Self {
        let mut leaving: HashMap<&Path, usize> = HashMap::new();
        for (from, _) in moves {
            if let Some(dir) = Path::new(from).parent().filter(|d| !d.as_os_str().is_empty()) {
                let n = leaving.entry(dir).or_default();
                *n = n.saturating_add(1);
            }
        }
        let mut budget = LIST_ENTRIES_AT_MOST;
        let mut folders = HashMap::new();
        for (dir, n) in leaving {
            if n < LIST_FOLDER_AT {
                continue;
            }
            let Some(names) = inner.list_dir(dir, budget) else { continue };
            // (an override that lists more than the budget it was given breaks the contract: not trusted)
            let Some(left) = budget.checked_sub(names.len()) else { continue };
            budget = left;
            // (any name that is no ASCII text: the listing can't say what another name's other case is)
            let xmp: Option<HashSet<String>> = names
                .iter()
                .map(|n| n.to_str().filter(|n| n.is_ascii()).map(str::to_ascii_lowercase))
                .collect::<Option<Vec<_>>>()
                .map(|v| v.into_iter().filter(|n| n.ends_with(".xmp")).collect());
            if let Some(xmp) = xmp {
                folders.insert(dir.to_path_buf(), xmp);
            }
        }
        ListedSources {
            inner,
            folders: std::cell::RefCell::new(folders),
            keep: Default::default(),
            made: Default::default(),
            retired: Default::default(),
        }
    }

    /// Copy, never move, the sidecars at `paths` ([`MoveFs::keeps`]).
    fn keeping(self, paths: &[PathBuf]) -> Self {
        *self.keep.borrow_mut() = paths.iter().map(|p| crate::sidecar_owner::path_key(&p.to_string_lossy())).collect();
        self
    }

    /// From now on also copy, never move, the sidecars this batch retired: undoing a failed batch must put them back.
    fn keep_what_was_retired(&self) {
        let retired = self.retired.borrow();
        self.keep.borrow_mut().extend(retired.iter().map(|p| crate::sidecar_owner::path_key(&p.to_string_lossy())));
    }

    /// Whether the listing shows `p`, a sidecar name, is not there.
    fn surely_absent(&self, p: &Path) -> bool {
        let Ok(folders) = self.folders.try_borrow() else { return false };
        let (Some(xmp), Some(name)) = (p.parent().and_then(|d| folders.get(d)), p.file_name().and_then(|n| n.to_str())) else { return false };
        p.to_str().is_some_and(|s| s.ends_with(name))
            && name.len() > ".xmp".len()
            && name.to_ascii_lowercase().ends_with(".xmp")
            && crate::sync::plain_name(name)
            && !crate::sync::asks_the_disk(name)
            && !xmp.contains(&name.to_ascii_lowercase())
    }

    /// A file arrived at `p`: a `.xmp` joins its folder's names.
    fn arrived(&self, p: &Path) {
        let Some(dir) = p.parent() else { return };
        let Ok(mut folders) = self.folders.try_borrow_mut() else { return };
        let Some(xmp) = folders.get_mut(dir) else { return };
        match p.file_name().and_then(|n| n.to_str()).filter(|n| n.is_ascii()) {
            Some(name) if name.to_ascii_lowercase().ends_with(".xmp") => {
                xmp.insert(name.to_ascii_lowercase());
            }
            Some(_) => {}
            None => {
                folders.remove(dir);
            }
        }
    }
}

impl MoveFs for ListedSources<'_> {
    fn exists(&self, p: &Path) -> bool {
        self.inner.exists(p)
    }
    fn is_file(&self, p: &Path) -> bool {
        !self.surely_absent(p) && self.inner.is_file(p)
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        self.inner.same_file(a, b)
    }
    fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        let moved = self.inner.rename_no_replace(a, b);
        if moved.is_ok() {
            self.arrived(b);
            self.made.borrow_mut().insert(crate::sidecar_owner::path_key(&b.to_string_lossy()));
        }
        moved
    }
    fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        let copied = self.inner.copy_no_replace(a, b);
        if copied.is_ok() {
            self.arrived(b);
            self.made.borrow_mut().insert(crate::sidecar_owner::path_key(&b.to_string_lossy()));
        }
        copied
    }
    fn keeps(&self, sidecar: &Path) -> bool {
        self.keep.borrow().contains(&crate::sidecar_owner::path_key(&sidecar.to_string_lossy())) || self.inner.keeps(sidecar)
    }
    fn retired(&self, source: &Path, kept: &Path) {
        // (a packet this batch copied to the name was ours: dropping its source loses nothing and undoing it moves it back)
        if !self.made.borrow().contains(&crate::sidecar_owner::path_key(&kept.to_string_lossy())) {
            self.retired.borrow_mut().push(kept.to_path_buf());
        }
        self.inner.retired(source, kept);
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        self.inner.remove_file(p)
    }
    fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
        self.inner.stem_sibling(sidecar)
    }
    fn listed(&self, p: &Path) -> bool {
        self.inner.listed(p)
    }
    fn list_dir(&self, dir: &Path, budget: usize) -> Option<Vec<std::ffi::OsString>> {
        self.inner.list_dir(dir, budget)
    }
    fn packet_version(&self, path: &Path) -> std::io::Result<PacketVersion> {
        self.inner.packet_version(path)
    }
}

/// Move the files `moves` names, all or nothing: after a failure the earlier moves are undone.
/// Moves that can't be undone (e.g. the network share went away) are reported, not ignored.
#[cfg(test)]
pub(crate) fn move_all(fs: &dyn MoveFs, moves: &[(String, String)]) -> std::result::Result<(), BatchMoveError> {
    move_all_keeping(fs, moves, &[]).map(|_| ())
}

/// [`move_all`] that copies, never moves, the sidecars at `keep` ([`MoveFs::keeps`]), and answers the destination sidecars
/// it found already holding the source's packet (so it dropped the source: the batch can only be undone by copying
/// those back, the history entry of the reverse step says so).
pub(crate) fn move_all_keeping(fs: &dyn MoveFs, moves: &[(String, String)], keep: &[PathBuf]) -> std::result::Result<Vec<PathBuf>, BatchMoveError> {
    let listed = ListedSources::new(fs, moves).keeping(keep);
    let fs: &dyn MoveFs = &listed;
    let mut done: Vec<&(String, String)> = Vec::new();
    for m in beside_raws_first(moves) {
        let Err(e) = move_file_with(fs, &m.0, &m.1) else {
            done.push(m);
            continue;
        };
        let mut message = e.message;
        let mut pending_sidecars = e.pending_sidecars;
        let mut stuck = Vec::new();
        if e.moved {
            stuck.push(m.clone());
        }
        // the earlier moves go back, and the packets they dropped sources beside come back by copy
        listed.keep_what_was_retired();
        for d in done.iter().rev() {
            if let Err(mut e) = move_file_with(fs, &d.1, &d.0) {
                message.push_str(&format!("; {} could not be moved back to {}: {}", d.1, d.0, e.message));
                if !e.moved {
                    stuck.push((*d).clone());
                }
                pending_sidecars.append(&mut e.pending_sidecars);
            }
        }
        return Err(BatchMoveError { message, stuck, pending_sidecars });
    }
    Ok(listed.retired.take())
}

/// `moves` in the order they run: a file that is no raw goes ahead of the raw of its stem leaving the same folder, so
/// that raw's `<stem>.xmp` is still seen to be the raw's ([`MoveFs::stem_is_a_raws`]) and leaves with it. Moves that
/// take a name another frees keep their order.
fn beside_raws_first(moves: &[(String, String)]) -> Vec<&(String, String)> {
    let stem = |path: &str| folded_path(&Path::new(path).with_extension("").to_string_lossy());
    let sources: HashSet<String> = moves.iter().map(|m| folded_path(&m.0)).collect();
    let chained = moves.iter().any(|(from, to)| folded_path(to) != folded_path(from) && sources.contains(&folded_path(to)));
    let raws: HashSet<String> = moves.iter().filter(|m| crate::import::is_raw_pair_name(&m.0)).map(|m| stem(&m.0)).collect();
    let mut order: Vec<&(String, String)> = moves.iter().collect();
    if !chained {
        // (stable: everything else runs as it was asked)
        order.sort_by_key(|m| crate::import::is_raw_pair_name(&m.0) || !raws.contains(&stem(&m.0)));
    }
    order
}

/// Final `SetFile` and `SetCompanion` per photo (nested batches included), filtered by destination
/// only afterward: the records that follow the files that stayed at `to`.
fn file_ops_to(op: &Op, to: &HashSet<&str>, out: &mut Vec<Op>) {
    let mut pending = vec![op];
    let mut order = Vec::new();
    let mut final_ops = HashMap::new();
    while let Some(op) = pending.pop() {
        let key = match op {
            Op::Batch { ops } => {
                pending.extend(ops.iter().rev());
                continue;
            }
            Op::SetFile { id, .. } => (*id, false),
            Op::SetCompanion { id, .. } => (*id, true),
            _ => continue,
        };
        if final_ops.insert(key, op).is_none() {
            order.push(key);
        }
    }
    out.extend(order.into_iter().filter_map(|key| {
        let op = final_ops.get(&key).copied()?;
        let path = match op {
            Op::SetFile { source: Source::File { path }, .. } => path,
            Op::SetCompanion { companion: Some(path), .. } => path,
            _ => return None,
        };
        to.contains(path.as_str()).then(|| op.clone())
    }));
}

/// The photos a batch's `SetFile` ops name, or its `SetCompanion` ops when it has none of those:
/// what a rename's count and undo label say (virtual copies count, a companion JPEG doesn't).
fn photos_named(ops: &[Op]) -> usize {
    let files: HashSet<PhotoId> = ops.iter().filter_map(|op| if let Op::SetFile { id, .. } = op { Some(*id) } else { None }).collect();
    if !files.is_empty() {
        return files.len();
    }
    ops.iter().filter_map(|op| if let Op::SetCompanion { id, .. } = op { Some(*id) } else { None }).collect::<HashSet<_>>().len()
}

/// Each file moves once, and only when its path changes: virtual copies share their photo's file
/// and its companion JPEG, and a JPEG can be both a photo and another's companion.
fn once_each(moves: impl IntoIterator<Item = (String, String)>) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    moves.into_iter().filter(|(a, b)| Path::new(a) != Path::new(b) && seen.insert(PathBuf::from(a))).collect()
}

/// The photos among `ids` a rename handles, in order: photos sharing one file (virtual copies)
/// rename once. No file-system calls.
pub fn rename_photos(cat: &lcc_catalog::Catalog, ids: &[PhotoId]) -> Vec<std::sync::Arc<Photo>> {
    let mut seen_paths: HashSet<String> = HashSet::new();
    ids.iter()
        .filter_map(|id| cat.photo(*id))
        .filter(|p| match &p.source {
            Source::File { path } => seen_paths.insert(path.clone()),
            _ => true,
        })
        .cloned()
        .collect()
}

/// The companion JPEG (issue #1692) that goes along with each of the raw `files`: the one any
/// record of that file has, since the records sharing a file can differ (import points one at a
/// newly found JPEG). A JPEG that is also a photo of its own stays with its own record.
pub(crate) fn travelling_companions(cat: &lcc_catalog::Catalog, files: &HashSet<&str>) -> HashMap<String, String> {
    let recorded: Vec<(&str, &str)> = cat
        .photos()
        .filter_map(|p| match (&p.source, p.companion_jpeg.as_deref()) {
            (Source::File { path }, Some(c)) if files.contains(path.as_str()) => Some((path.as_str(), c)),
            _ => None,
        })
        .collect();
    let mut out = HashMap::new();
    if recorded.is_empty() {
        return out;
    }
    let wanted: HashSet<String> = recorded.iter().map(|(_, c)| folded_path(c)).collect();
    let own: HashSet<String> = cat
        .photos()
        .filter_map(|p| if let Source::File { path } = &p.source { Some(folded_path(path)) } else { None })
        .filter(|k| wanted.contains(k))
        .collect();
    for (file, companion) in recorded {
        if !own.contains(&folded_path(companion)) {
            out.entry(file.to_string()).or_insert_with(|| companion.to_string());
        }
    }
    out
}

/// `photos` (from [`rename_photos`]) with the companion JPEG a rename of each takes along as its
/// [`Photo::companion_jpeg`] ([`travelling_companions`]), for planning. Reads the whole catalog:
/// not for every frame.
pub fn with_companions(cat: &lcc_catalog::Catalog, mut photos: Vec<std::sync::Arc<Photo>>) -> Vec<std::sync::Arc<Photo>> {
    let files: HashSet<&str> = photos.iter().filter_map(|p| if let Source::File { path } = &p.source { Some(path.as_str()) } else { None }).collect();
    let companions = travelling_companions(cat, &files);
    drop(files);
    for p in &mut photos {
        let Source::File { path } = &p.source else { continue };
        let companion = companions.get(path).cloned();
        if p.companion_jpeg != companion {
            std::sync::Arc::make_mut(p).companion_jpeg = companion;
        }
    }
    photos
}

/// The names a batch has claimed for files that have not moved yet, compared as a volume that
/// ignores case and Unicode composition would ([`crate::export::TakenNames`]).
#[derive(Default)]
pub(crate) struct Claims {
    /// Photo, companion and sidecar target paths.
    names: crate::export::TakenNames,
    /// `source sidecar NUL target`: the files sharing a packet take it to one name.
    packets: crate::export::TakenNames,
}

impl Claims {
    fn packet_key(from: &Path, to: &Path) -> String {
        format!("{}\0{}", from.display(), to.display())
    }

    /// The sidecars `from` brings to the naming of `to`, in either spelling.
    fn sources(fs: &dyn MoveFs, from: &str, naming: SidecarNaming) -> Vec<PathBuf> {
        [false, true].into_iter().map(|upper| sidecar_name(from, naming, upper)).filter(|p| fs.is_file(p)).collect()
    }

    /// What stands in the way of `from` (a photo or a companion JPEG) becoming `to`: the taken
    /// name, which is `to` itself or one of its sidecar names; `None` when the file and every
    /// sidecar it brings can go there. A sidecar name is taken when another file's packet is, or
    /// will be, under it: the move would otherwise leave this file's own behind and put the photo
    /// beside the wrong one.
    fn blocker(&self, fs: &ListedSources<'_>, exists: &dyn Fn(&Path) -> bool, from: &str, to: &str) -> Option<PathBuf> {
        let (f, t) = (Path::new(from), Path::new(to));
        if self.names.contains(to) {
            return Some(t.to_path_buf());
        }
        if f == t {
            return None;
        }
        // this very file, maybe spelled differently (case-insensitive volume)? By identity: on a
        // case-sensitive volume `img_1.jpg` may be another photo
        let same = folded_path(from) == folded_path(to) && exists(t) && fs.same_file(f, t);
        if !same && exists(t) {
            return Some(t.to_path_buf());
        }
        for naming in [SidecarNaming::Stem, SidecarNaming::Full] {
            let sources = Self::sources(fs, from, naming);
            for upper in [false, true] {
                let dst = sidecar_name(to, naming, upper);
                if !sources.is_empty()
                    && self.names.contains(&dst.to_string_lossy())
                    && !sources.iter().any(|s| self.packets.contains(&Self::packet_key(s, &dst)))
                {
                    return Some(dst);
                }
                if fs.surely_absent(&dst) || !exists(&dst) {
                    continue;
                }
                let free = if sources.is_empty() {
                    // the stem sidecar of a photo already there is that photo's, as a raw + JPEG
                    // pair has it; one no file uses would be read as this photo's
                    naming == SidecarNaming::Stem && fs.stem_sibling(&dst).is_some()
                } else {
                    sources.iter().any(|s| fs.same_file(s, &dst) || same_packet(fs, s, &dst))
                };
                if !free {
                    return Some(dst);
                }
            }
        }
        None
    }

    /// Claim `to` and the sidecar names `from` brings there.
    fn claim(&mut self, fs: &dyn MoveFs, from: &str, to: &str) {
        let mut names = vec![to.to_string()];
        for naming in [SidecarNaming::Stem, SidecarNaming::Full] {
            let dst = sidecar_name(to, naming, false);
            self.packets.extend(Self::sources(fs, from, naming).iter().map(|s| Self::packet_key(s, &dst)));
            names.push(dst.to_string_lossy().to_string());
        }
        self.names.extend(names);
    }
}

/// What stands in the way of a photo, with its companion JPEG, taking new paths ([`Claims::pair_blocker`]).
#[derive(Debug, PartialEq)]
pub(crate) enum Blocked {
    /// The taken name: the photo's new path, or one of its sidecars'.
    Photo(PathBuf),
    /// The taken name: the companion JPEG's new path, or one of its sidecars'.
    Companion(PathBuf),
}

impl Claims {
    /// The companion JPEG of the photo at `path` that a rename or a move takes along, from the one recorded for it
    /// (`recorded`): a companion that is a file on the disk and is not the photo itself (spelled another way). `None`
    /// when there is none to move: a missing companion has nothing to take.
    pub(crate) fn companion_to_move<'a>(fs: &dyn MoveFs, path: &str, recorded: Option<&'a str>) -> Option<&'a str> {
        recorded.filter(|c| folded_path(c) != folded_path(path) && fs.is_file(Path::new(c)))
    }

    /// What stops the pair `photo` (from, to) and its `companion` (from, to) becoming those paths: the photo's names
    /// first, then the companion's, each with the sidecar names it brings ([`Claims::blocker`]). The one check for a rename
    /// and for a move to another folder, so neither can leave the companion's names out of it.
    pub(crate) fn pair_blocker(
        &self,
        fs: &ListedSources<'_>,
        exists: &dyn Fn(&Path) -> bool,
        photo: (&str, &str),
        companion: Option<(&str, &str)>,
    ) -> Option<Blocked> {
        if let Some(taken) = self.blocker(fs, exists, photo.0, photo.1) {
            return Some(Blocked::Photo(taken));
        }
        let (from, to) = companion?;
        self.blocker(fs, exists, from, to).map(Blocked::Companion)
    }

    /// Claim the paths of the pair [`Claims::pair_blocker`] cleared: the photo's and the companion's, with the sidecar
    /// names each brings.
    pub(crate) fn claim_pair(&mut self, fs: &dyn MoveFs, photo: (&str, &str), companion: Option<(&str, &str)>) {
        if let Some((from, to)) = companion {
            self.claim(fs, from, to);
        }
        self.claim(fs, photo.0, photo.1);
    }
}

/// [`Session::plan_rename`] for [`rename_photos`] (through [`with_companions`]), with the "is this
/// name taken on disk?" check supplied: the Rename dialog plans its preview on a worker thread (a
/// check can block on a slow drive). Whether a case-only change names this very file, and whose
/// packet a sidecar holds, is decided on the disk.
pub fn plan_rename_photos(photos: &[std::sync::Arc<Photo>], template: &str, start: usize, exists: &dyn Fn(&str) -> bool) -> Vec<RenamePlan> {
    plan_rename_core(photos, template, start, &|p| exists(&p.to_string_lossy()), &RealFs)
}

/// What the Rename window shows about a batch: the first new names and the last one, how many
/// names were already taken (and so got `-1` added), and the first start number that leaves none.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct RenameSummary {
    pub total: usize,
    pub first: Vec<RenamePlan>,
    pub last: Option<RenamePlan>,
    /// For each of `first`: its name was taken, so it got `-1` (or more) added.
    pub first_bumped: Vec<bool>,
    /// Whether `last` got `-1` (or more) added.
    pub last_bumped: bool,
    /// Photos whose wanted name is taken by another file (or by an earlier photo of the batch).
    pub in_use: usize,
    /// The first start number, after `start`, whose names are all free (`None` when none are taken).
    pub first_free: Option<usize>,
}

/// Whether the companion JPEG of `plan` lands under another name than its photo's (`Trip-1.JPG` for
/// `Trip-1.CR2`): something else is in its way, and `apply_rename` would give it a `-1`.
fn companion_bumped(plan: &RenamePlan) -> bool {
    let Some((from, to)) = &plan.companion else { return false };
    let ext = Path::new(from).extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let (to_stem, _) = split_ext(&plan.to);
    Path::new(to).file_name().is_none_or(|n| n.to_string_lossy() != format!("{to_stem}{ext}"))
}

/// How many photos of a batch get a name other than the one the template gives them, for the photo or
/// for its companion JPEG: the same plan `apply_rename` carries out.
fn names_in_use(photos: &[std::sync::Arc<Photo>], plans: &[RenamePlan], template: &str, start: usize) -> (usize, Option<usize>, Vec<bool>) {
    let mut count = 0;
    let mut last = None;
    let mut flags = Vec::with_capacity(plans.len());
    for (i, (p, plan)) in photos.iter().zip(plans).enumerate() {
        let taken = plan.to != expand(template, p, start.saturating_add(i)) || companion_bumped(plan);
        flags.push(taken);
        if taken {
            count += 1;
            last = Some(i);
        }
    }
    (count, last, flags)
}

/// [`plan_rename_photos`] summed up for the window: the first `rows` plans, the last, how many names
/// are in use and the first start number that leaves none in use. Plans the whole batch, so run it
/// off the UI thread.
pub fn summarize_rename(photos: &[std::sync::Arc<Photo>], template: &str, start: usize, rows: usize, exists: &dyn Fn(&str) -> bool) -> RenameSummary {
    let plans = plan_rename_photos(photos, template, start, exists);
    let (in_use, mut last_bumped, flags) = names_in_use(photos, &plans, template, start);
    let mut first_free = None;
    if in_use > 0 {
        let mut s = start;
        for _ in 0..64 {
            let Some(i) = last_bumped else { break };
            s = s.saturating_add(i + 1);
            let again = plan_rename_photos(photos, template, s, exists);
            let (n, l, _) = names_in_use(photos, &again, template, s);
            if n == 0 {
                first_free = Some(s);
                break;
            }
            last_bumped = l;
        }
    }
    RenameSummary {
        total: plans.len(),
        first: plans.iter().take(rows).cloned().collect(),
        last: plans.last().cloned(),
        first_bumped: flags.iter().take(rows).copied().collect(),
        last_bumped: flags.last().copied().unwrap_or(false),
        in_use,
        first_free,
    }
}

/// One block of a file-name template: typed text, or a `{tag}` (the text between the braces).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Text(String),
    Tag(String),
}

/// Splits a template into blocks. A `{` that closes nowhere stays text, so every template, old or
/// hand-written, shows as blocks and [`join_blocks`] gives back exactly the template.
pub fn split_blocks(template: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut rest = template;
    while !rest.is_empty() {
        match rest.find('{') {
            Some(i) => match rest.get(i..).and_then(|r| r.find('}')) {
                Some(j) => {
                    if i > 0 {
                        out.push(Block::Text(rest.get(..i).unwrap_or_default().to_string()));
                    }
                    out.push(Block::Tag(rest.get(i + 1..i + j).unwrap_or_default().to_string()));
                    rest = rest.get(i + j + 1..).unwrap_or_default();
                }
                None => {
                    out.push(Block::Text(rest.to_string()));
                    break;
                }
            },
            None => {
                out.push(Block::Text(rest.to_string()));
                break;
            }
        }
    }
    out
}

/// The template of `blocks`; the inverse of [`split_blocks`].
pub fn join_blocks(blocks: &[Block]) -> String {
    blocks
        .iter()
        .map(|b| match b {
            Block::Text(t) => t.clone(),
            Block::Tag(t) => format!("{{{t}}}"),
        })
        .collect()
}

/// Plan renaming `photos`: `exists` says whether something answers to a path, `fs` the rest.
fn plan_rename_core(
    photos: &[std::sync::Arc<Photo>],
    template: &str,
    start: usize,
    exists: &dyn Fn(&Path) -> bool,
    fs: &dyn MoveFs,
) -> Vec<RenamePlan> {
    let leaving: Vec<(String, String)> =
        photos.iter().filter_map(|p| if let Source::File { path } = &p.source { Some((path.clone(), path.clone())) } else { None }).collect();
    let fs = ListedSources::new(fs, &leaving);
    let mut claims = Claims::default(); // target paths/names claimed in this batch
    let mut out = Vec::new();
    for (i, p) in photos.iter().enumerate() {
        let seq = start.saturating_add(i);
        let want = expand(template, p, seq);
        let (stem, ext) = split_ext(&want);
        // the name as expanded, else numbered from -1; with every number taken, the name as
        // expanded stays in the plan, marked as a problem, and the move refuses to run
        let exhausted = std::cell::Cell::new(false);
        let pick = |free: &dyn Fn(&str) -> bool| {
            if free(&want) {
                want.clone()
            } else {
                let ext = (!ext.is_empty()).then_some(ext);
                lcc_catalog::safe_file::first_free_numbered(stem, ext, 1, free).unwrap_or_else(|| {
                    exhausted.set(true);
                    want.clone()
                })
            }
        };
        let mut companion = None;
        let (to, from_path, to_path) = match &p.source {
            Source::File { path } => {
                let dir = Path::new(path).parent().map(Path::to_path_buf).unwrap_or_default();
                let beside = |name: &str| dir.join(name).to_string_lossy().to_string();
                // the companion JPEG (issue #1692) follows the photo's new name, keeping its own
                // extension: `Trip-1.CR2` puts `Trip-1.JPG` beside it, so a name is free only for
                // both. One that isn't on disk has nothing to move.
                let c_from = Claims::companion_to_move(&fs, path, p.companion_jpeg.as_deref());
                let c_ext = c_from.and_then(|c| Path::new(c).extension()).map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
                let c_name = |name: &str| format!("{}{c_ext}", split_ext(name).0);
                let c_target = |name: &str| c_from.map(|_| beside(&c_name(name)));
                let name = pick(&|name| {
                    let (to_path, c_to) = (beside(name), c_target(name));
                    claims.pair_blocker(&fs, exists, (path, &to_path), c_from.zip(c_to.as_deref())).is_none()
                });
                let to_path = beside(&name);
                let c_to = c_target(&name);
                claims.claim_pair(&fs, (path, &to_path), c_from.zip(c_to.as_deref()));
                companion = c_from.zip(c_to).map(|(c, to)| (c.to_string(), to));
                (name, Some(path.clone()), Some(to_path))
            }
            Source::Demo { .. } => {
                let name = pick(&|name| !claims.names.contains(&format!("demo:{name}")));
                claims.names.extend([format!("demo:{name}")]);
                (name, None, None)
            }
        };
        let problem =
            exhausted.get().then(|| format!("No free name for {} after {} tries", p.file_name, lcc_catalog::safe_file::NUMBERED_NAME_TRIES));
        out.push(RenamePlan { id: p.id.0, from: p.file_name.clone(), to, from_path, to_path, companion, problem });
    }
    out
}

impl Session {
    /// Plan renaming `ids` with `template` (sequence numbers from `start`), resolving collisions.
    pub fn plan_rename(&self, ids: &[PhotoId], template: &str, start: usize) -> Vec<RenamePlan> {
        self.plan_rename_with(&RealFs, ids, template, start)
    }

    /// [`Session::plan_rename`] on the file system `fs`.
    pub(crate) fn plan_rename_with(&self, fs: &dyn MoveFs, ids: &[PhotoId], template: &str, start: usize) -> Vec<RenamePlan> {
        let photos = with_companions(&self.catalog, rename_photos(&self.catalog, ids));
        plan_rename_core(&photos, template, start, &|p| fs.exists(p), fs)
    }

    /// Carry out `plans`: move the files (rolled back on failure), then commit one undoable op
    /// that updates the photos (and their virtual copies).
    ///
    /// When a failure can't be fully rolled back, the files that kept their new names are
    /// committed as a smaller undoable rename, so the library points at them (nothing goes
    /// missing), and the error lists them (old → new).
    pub fn apply_rename(&mut self, plans: &[RenamePlan]) -> Result<usize> {
        self.apply_rename_with(&RealFs, plans)
    }

    /// Complete retained repairs before a file or folder change can stale their exact paths.
    pub(crate) fn repair_sidecars_with(&mut self, fs: &dyn MoveFs) -> Result<()> {
        // files are about to move: a background sidecar write still queued would land at the old name
        self.settle_sidecar_writes()?;
        // (and so would metadata being written into an image file)
        self.settle_embedded_write()?;
        for repair in self.pending_sidecar_repairs.iter().chain(self.undo.iter().chain(&self.redo).flat_map(|e| &e.retry_sidecars)) {
            repair.validate_repair(fs).map_err(EngineError::Other)?;
        }
        retry_sidecars(fs, &mut self.pending_sidecar_repairs).map_err(EngineError::Other)?;
        for entry in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            retry_sidecars(fs, &mut entry.retry_sidecars).map_err(EngineError::Other)?;
        }
        Ok(())
    }

    pub(crate) fn repair_sidecars_for_paths(&mut self, paths: &[PathBuf], fs: &dyn MoveFs) -> Result<()> {
        self.validate_sidecar_packets_for_paths(paths, fs)?;
        retry_sidecars_for_paths(fs, &mut self.pending_sidecar_repairs, paths).map_err(EngineError::Other)?;
        for entry in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            retry_sidecars_for_paths(fs, &mut entry.retry_sidecars, paths).map_err(EngineError::Other)?;
        }
        Ok(())
    }

    /// A healthy shared packet may be saved while another photo's repair is unavailable.
    /// Check its retained content too, without forcing that unrelated physical operation.
    pub(crate) fn validate_sidecar_packets_for_paths(&self, paths: &[PathBuf], fs: &dyn MoveFs) -> Result<()> {
        for repair in self.pending_sidecar_repairs.iter().chain(self.undo.iter().chain(&self.redo).flat_map(|e| &e.retry_sidecars)) {
            if paths.iter().any(|path| repair.touches(fs, path)) {
                repair.validate_repair(fs).map_err(EngineError::Other)?;
            } else {
                for packet in &repair.companions {
                    if paths.iter().any(|path| fs.same_file(path, &packet.path)) {
                        packet.validate(fs).map_err(EngineError::Other)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Only a successful application write updates a retained content version. Atomic writes
    /// replace inodes; aliases that now resolve to the written path observe the new content.
    pub(crate) fn note_sidecar_write(&mut self, path: &Path, bytes: &[u8]) {
        let version = PacketVersion::of(bytes);
        for repair in self.pending_sidecar_repairs.iter_mut().chain(self.undo.iter_mut().chain(&mut self.redo).flat_map(|e| &mut e.retry_sidecars)) {
            for packet in &mut repair.companions {
                if RealFs.same_file(path, &packet.path) {
                    packet.version = Some(version);
                }
            }
        }
    }

    /// [`Session::apply_rename`] on the file system `fs`.
    pub(crate) fn apply_rename_with(&mut self, fs: &dyn MoveFs, plans: &[RenamePlan]) -> Result<usize> {
        if let Some(why) = plans.iter().find_map(|p| p.problem.clone()) {
            return Err(EngineError::Other(why));
        }
        self.apply_file_plans(fs, plans, &|n| format!("Rename {n} Photo{}", if n == 1 { "" } else { "s" }))
    }

    /// Carry out `plans` (renames or moves to another folder): move the files with their sidecars
    /// (all or nothing), then commit one undoable op, labelled `label(count)`, that points the
    /// photos (and their virtual copies) at the new paths. Undo moves the files back.
    pub(crate) fn apply_file_plans(&mut self, fs: &dyn MoveFs, plans: &[RenamePlan], label: &dyn Fn(usize) -> String) -> Result<usize> {
        // A partly completed rename can already have the requested photo name. Repair
        // its sidecars before treating that empty move list as a successful retry.
        self.repair_sidecars_with(fs)?;
        let mut ops = Vec::new();
        let by_path: HashMap<&str, &RenamePlan> = plans.iter().filter_map(|p| p.from_path.as_deref().map(|f| (f, p))).collect();
        // the photos' files, then their companions
        let moves = once_each(
            plans.iter().filter_map(|pl| pl.from_path.clone().zip(pl.to_path.clone())).chain(plans.iter().filter_map(|pl| pl.companion.clone())),
        );
        let moved: HashMap<&Path, &str> = moves.iter().map(|(a, b)| (Path::new(a), b.as_str())).collect();
        for p in self.catalog.photos() {
            let plan = match &p.source {
                Source::File { path } => by_path.get(path.as_str()).copied(),
                Source::Demo { .. } => plans.iter().find(|x| x.id == p.id.0 && x.from_path.is_none()),
            };
            // a record's companion follows its file, in the same undo step, whichever plan moved it
            let companion = p.companion_jpeg.as_deref().and_then(|c| moved.get(Path::new(c)).copied());
            if let Some(plan) = plan {
                let source = match &plan.to_path {
                    Some(t) if matches!(&p.source, Source::File { path } if Path::new(path) == Path::new(t)) => p.source.clone(),
                    Some(t) => Source::File { path: t.clone() },
                    None => p.source.clone(),
                };
                if plan.to != p.file_name || source != p.source {
                    ops.push(Op::SetFile { id: p.id, file_name: plan.to.clone(), source });
                }
            }
            if let Some(to) = companion {
                ops.push(Op::SetCompanion { id: p.id, companion: Some(to.to_string()) });
            }
        }
        let n = photos_named(&ops);
        let commit = !ops.is_empty();
        let op = Op::Batch { ops };
        let retired = match move_all_keeping(fs, &moves, &[]) {
            Ok(retired) => retired,
            Err(e) => return Err(EngineError::Other(self.follow_stuck(&op, e, true).0)),
        };
        if commit && let Err(err) = self.commit_file_step(&label(n), op, retired.clone()) {
            // (the sidecars the move dropped come back by copy)
            let back: Vec<(String, String)> = moves.iter().rev().map(|(a, b)| (b.clone(), a.clone())).collect();
            if let Err(e) = move_all_keeping(fs, &back, &retired) {
                return Err(EngineError::Other(format!("{err}; the renamed files could not all be moved back: {}", e.message)));
            }
            return Err(err);
        }
        Ok(n)
    }

    /// After a failed batch of moves for `op`: point the photos whose files stayed moved at
    /// their new paths (an undoable "partly" rename when `undoable`, otherwise a plain logged
    /// change), so the library matches the disk. Returns the message and, for a history retry,
    /// the correction's inverse file ops (so a retry doesn't lose the original paths).
    pub(crate) fn follow_stuck(&mut self, op: &Op, e: BatchMoveError, undoable: bool) -> (String, Vec<Op>) {
        let mut msg = e.message;
        let pending_sidecars = e.pending_sidecars;
        if e.stuck.is_empty() && (!undoable || pending_sidecars.is_empty()) {
            return (msg, Vec::new());
        }
        let to: HashSet<&str> = e.stuck.iter().map(|m| m.1.as_str()).collect();
        let mut keep = Vec::new();
        file_ops_to(op, &to, &mut keep);
        let photos = photos_named(&keep);
        let list: Vec<String> = e.stuck.iter().map(|(a, b)| format!("{a} → {b}")).collect();
        let n = e.stuck.len();
        let s = if n == 1 { "" } else { "s" };
        let fix = Op::Batch { ops: keep };
        let mut inverses = Vec::new();
        let applied = if undoable {
            let label = if n == 0 {
                "Repair Rename Sidecars".to_string()
            } else {
                format!("Rename {photos} Photo{} (partly)", if photos == 1 { "" } else { "s" })
            };
            self.commit_file_step(&label, fix, Vec::new()).map(|()| {
                if let Some(entry) = self.undo.last_mut() {
                    entry.retry_sidecars.extend(pending_sidecars);
                }
            })
        } else {
            match self.apply_catalog(fix.clone()) {
                Ok(inv) => {
                    inverses = match inv {
                        Op::Batch { ops } => ops,
                        op => vec![op],
                    };
                    self.pending_log.push(fix);
                    Ok(())
                }
                Err(e) => Err(e),
            }
        };
        match applied {
            Ok(()) if n > 0 => msg
                .push_str(&format!(". {n} file{s} could not be moved back and kept the new name; the library now points there: {}", list.join(", "))),
            Ok(()) => {}
            Err(err) => msg.push_str(&format!(
                ". {n} file{s} could not be moved back and the library could not follow ({err}); relink with Find Missing Photos: {}",
                list.join(", ")
            )),
        }
        (msg, inverses)
    }

    /// [`Session::commit`] of a step that moves files (Rename Photos, Move to Folder, and the correction after one of them
    /// failed halfway): its entry says so, so that undoing and redoing it move its `SetCompanion` records' companion JPEGs
    /// too ([`Session::file_moves`]), also when no photo file of the step changes its name. `kept` are the destination
    /// sidecars the move found holding the source's packet already, which undo copies back instead of moving
    /// ([`move_all_keeping`]).
    pub(crate) fn commit_file_step(&mut self, label: &str, op: Op, kept: Vec<PathBuf>) -> Result<()> {
        self.commit(label, op)?;
        if let Some(entry) = self.undo.last_mut() {
            entry.moves_companions = true;
            entry.kept_sidecars = kept;
        }
        Ok(())
    }

    /// [`Session::file_moves`] of a history step.
    pub(crate) fn file_moves_of(&self, entry: &crate::UndoEntry) -> Vec<(String, String)> {
        self.file_moves(&entry.op, entry.moves_companions)
    }

    /// Physical moves to the final `SetFile` destination of each photo. A merged history
    /// batch can rename the same photo repeatedly; intermediate catalog paths need no file.
    /// `companions`: the step moves files ([`UndoEntry::moves_companions`]), so its `SetCompanion` records are file
    /// moves of the companion JPEGs too; otherwise (an import, a folder rename, move or relink) they only re-point a
    /// record at a companion that is already there.
    pub(crate) fn file_moves(&self, op: &Op, companions: bool) -> Vec<(String, String)> {
        let mut pending = vec![op];
        let mut order = Vec::new();
        let mut targets = HashMap::new();
        // companions (issue #1692): their own moves, in op order after the photos'
        let mut companion_ops = Vec::new();
        while let Some(op) = pending.pop() {
            match op {
                Op::Batch { ops } => pending.extend(ops.iter().rev()),
                Op::SetFile { id, source, .. } if targets.insert(*id, source).is_none() => {
                    order.push(*id);
                }
                Op::SetCompanion { id, companion: Some(c) } => companion_ops.push((*id, c.clone())),
                _ => {}
            }
        }
        let photos = order.into_iter().filter_map(|id| {
            let Source::File { path: to } = targets.get(&id).copied()? else { return None };
            let Source::File { path: from } = &self.catalog.photo(id)?.source else { return None };
            Some((from.clone(), to.clone()))
        });
        let companion_moves = companion_ops.into_iter().filter(|_| companions).filter_map(|(id, to)| {
            let from = self.catalog.photo(id)?.companion_jpeg.clone()?;
            Some((from, to))
        });
        once_each(photos.chain(companion_moves))
    }
}

#[cfg(test)]
pub(crate) mod tests_listed {
    use super::*;
    use std::cell::Cell;

    /// The real disk, counting the questions about `.xmp` names.
    struct Counting {
        asked: Cell<usize>,
    }
    impl MoveFs for Counting {
        fn exists(&self, p: &Path) -> bool {
            RealFs.exists(p)
        }
        fn is_file(&self, p: &Path) -> bool {
            if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp")) {
                self.asked.set(self.asked.get().saturating_add(1));
            }
            RealFs.is_file(p)
        }
        fn same_file(&self, a: &Path, b: &Path) -> bool {
            RealFs.same_file(a, b)
        }
        fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            RealFs.rename_no_replace(a, b)
        }
        fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            RealFs.copy_no_replace(a, b)
        }
        fn remove_file(&self, p: &Path) -> std::io::Result<()> {
            RealFs.remove_file(p)
        }
        fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
            RealFs.stem_sibling(sidecar)
        }
    }

    /// Moving many photos out of a folder asks the disk about the sidecars the folder lists only:
    /// the photo with a sidecar still takes it along, the others cost no question.
    #[test]
    fn a_big_move_asks_only_for_the_sidecars_the_folder_lists() {
        let dir = std::env::temp_dir().join(format!("lc-listed-sources-{}", std::process::id()));
        let (src, dst) = (dir.join("src"), dir.join("dst"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let n = LIST_FOLDER_AT * 2;
        for i in 0..n {
            std::fs::write(src.join(format!("p{i}.jpg")), b"x").unwrap();
        }
        std::fs::write(src.join("p3.xmp"), b"<x/>").unwrap();
        let moves: Vec<(String, String)> = (0..n)
            .map(|i| (src.join(format!("p{i}.jpg")).to_string_lossy().into(), dst.join(format!("p{i}.jpg")).to_string_lossy().into()))
            .collect();
        let fs = Counting { asked: Cell::new(0) };
        move_all(&fs, &moves).unwrap();
        assert!(dst.join("p3.xmp").is_file(), "the listed sidecar moved with its photo");
        assert!(!src.join("p3.xmp").exists());
        assert!(fs.asked.get() < n, "the disk was asked {} times for {n} photos", fs.asked.get());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Text people read (pages, books, web captions, slideshows: `lcc_layout::tokens`) and file names (here) share
    /// one list of codes. Where they still differ is in that module's table; this holds each difference.
    #[test]
    fn the_token_expanders_differ_only_where_written() {
        use lcc_layout::tokens::{Place, TextCodes, expand_in};
        let mut p = sample_photo();
        p.meta.focal_mm = Some(24.0);
        let mut info = crate::creations::photo_info_at(&lcc_catalog::Catalog::new(), &p, TextCodes::CURRENT, 7);
        (info.page, info.pages, info.total) = (2, 3, 9);
        // (template, text people read, file name)
        for (template, read, name) in [
            // the same in both
            ("{title}", "Harbour", "Harbour"),
            ("{Title}", "Harbour", "Harbour"),
            ("{ title }", "Harbour", "Harbour"),
            ("{camera}", "Canon EOS R5", "Canon EOS R5"),
            ("{name}", "IMG_0042", "IMG_0042"),
            ("{ext}", "CR3", "CR3"),
            ("{folder}", "DCIM", "DCIM"),
            ("{headline}", "First light on the pier", "First light on the pier"),
            ("{location}", "South Pier", "South Pier"),
            ("{city}", "Fleetwood", "Fleetwood"),
            ("{date:%d.%m.%Y}", "14.01.2026", "14.01.2026"),
            ("{date:%d %B %b %Y}", "14 January Jan 2026", "14 January Jan 2026"),
            ("{seq:5}", "00007", "00007"),
            ("{nope}", "{nope}", "{nope}"),
            // written for reading, or so that a file system takes it
            ("{filename}", "IMG_0042.CR3", "IMG_0042"),
            ("{date}", "2026-01-14", "20260114"),
            ("{iso}", "ISO 400", "400"),
            ("{shutter}", "1/250 s", "1/250"),
            ("{aperture}", "f/8", "8"),
            ("{focal}", "24 mm", "24mm"),
            ("{rating}", "★★★★", "4"),
            ("{keywords}", "harbour, dawn", "harbour dawn"),
            ("{seq}", "007", "7"),
            ("{{title}}", "{title}", "{{title}}"),
            // one side's alone
            ("{exposure}", "1/250 s at f/8", "{exposure}"),
            ("{dimensions}", "6000 × 4000", "{dimensions}"),
            ("{num}", "{num}", "0042"),
            ("{n}", "{n}", "7"),
            ("{custom}", "{custom}", "{custom}"),
            ("{text:Trip}", "{text:Trip}", ""),
        ] {
            for place in [Place::Page(TextCodes::CURRENT), Place::Web, Place::Slide] {
                assert_eq!(expand_in(place, template, &info), read, "{place:?} {template}");
            }
            assert_eq!(expand_tokens_with(template, &p, 7, 1, &|_, _, _| None), name, "name {template}");
        }
        // one place's alone
        for (template, page, web, slide) in
            [("{page}/{pages}", "2/3", "{page}/{pages}", "{page}/{pages}"), ("{sequence}/{total}", "{sequence}/{total}", "{sequence}/{total}", "7/9")]
        {
            for (place, want) in [(Place::Page(TextCodes::CURRENT), page), (Place::Web, web), (Place::Slide, slide)] {
                assert_eq!(expand_in(place, template, &info), want, "{place:?} {template}");
            }
        }
    }

    /// A name over the file system's limit is cut at a character boundary, for a file (with room for its
    /// extension and what is added after naming) and for a folder level (FX-224): at the limit, one byte
    /// below, one above, and a multi-byte character straddling the cut.
    #[test]
    fn names_are_cut_to_the_file_system_length_at_a_character_boundary() {
        let cut = |s: &str, max: usize| cap_name_bytes(s.to_string(), max);
        assert_eq!(cut(&"a".repeat(255), 255), ("a".repeat(255), false), "exactly 255");
        assert_eq!(cut(&"a".repeat(254), 255), ("a".repeat(254), false), "one below");
        assert_eq!(cut(&"a".repeat(256), 255), ("a".repeat(255), true), "one above");
        // é is two bytes: starting at byte 254 it would end at 256
        assert_eq!(cut(&format!("{}é", "a".repeat(254)), 255), ("a".repeat(254), true), "straddles the cut");
        assert_eq!(cut(&format!("{}é", "a".repeat(253)), 255), (format!("{}é", "a".repeat(253)), false), "ends at the cut");
        assert_eq!(cut(&format!("{}😀", "a".repeat(252)), 255), ("a".repeat(252), true), "four-byte character straddles");
        assert_eq!(cut(&format!("{}.. b", "a".repeat(253)), 255), ("a".repeat(253), true), "dots and spaces left at the end go");
        assert_eq!(cut("anything", 0), (String::new(), true));
        // a file's stem leaves room for its extension and the spare
        let room = MAX_NAME_BYTES - NAME_SPARE_BYTES - ".jpg".len();
        assert_eq!(cap_stem_bytes("x".repeat(room), 3), ("x".repeat(room), false));
        assert_eq!(cap_stem_bytes("x".repeat(room + 1), 3), ("x".repeat(room), true));
        let (kept, was_cut) = cap_stem_bytes("x".repeat(1000), 10_000);
        assert!(was_cut && kept.len() == NAME_SPARE_BYTES, "an absurd extension still leaves the spare: {}", kept.len());
        // Rename Photos and import folders
        let mut p = sample_photo();
        p.file_name = "IMG_1.NEF".into();
        p.meta.title = format!("{}é", "t".repeat(MAX_NAME_BYTES - 1));
        let renamed = expand("{title}", &p, 1);
        assert!(renamed.len() <= MAX_NAME_BYTES - NAME_SPARE_BYTES && renamed.ends_with(".NEF"), "{} bytes", renamed.len());
        let folders = expand_folder("{title}/{creator}", &p, 1);
        assert_eq!(folders[0], "t".repeat(MAX_NAME_BYTES - 1), "a folder level keeps up to 255 bytes");
        p.meta.title = "t".repeat(MAX_NAME_BYTES);
        assert_eq!(expand_folder("{title}", &p, 1), ["t".repeat(MAX_NAME_BYTES)], "exactly 255 stays whole");
    }

    /// Every name the app builds from a template (an export's file, Rename Photos, an import folder
    /// level, an Edit In copy) is `portable_name` of the expansion, each with its own replacement
    /// character and fallback: no forbidden or control character, no leading or trailing dot or
    /// space (a leading dot would hide the file), no reserved Windows device name.
    #[test]
    fn every_name_the_app_builds_follows_one_rule() {
        let mut p = sample_photo();
        p.file_name = "IMG_1.NEF".into();
        for title in [
            ".hidden",
            "..",
            "...",
            "a/b",
            "..\\..\\x",
            "What?",
            "\"Best\" <of> a|b*c",
            " lead",
            "trail. ",
            "tab\there",
            "CON",
            "nul.tar",
            "com7",
            "COM0",
            "Console",
            "LPT9.x",
            "é:ü",
            "",
            "  .  ",
            ". .hidden. .",
            "C:\\Windows",
        ] {
            p.meta.title = title.into();
            for (rep, built) in [('_', "export"), ('-', "rename"), ('-', "folder"), ('_', "edit")] {
                let want = portable_name(title, rep);
                // what nothing is left of falls back as each place always did
                let want = match (want.is_empty(), built) {
                    (false, _) => want,
                    (true, "folder") => "unknown".into(),
                    (true, "edit") => "IMG_1-Edit".into(),
                    (true, _) => "IMG_1".into(),
                };
                let got = match built {
                    "export" => crate::export::ExportOptions { naming: "{title}".into(), ..Default::default() }
                        .file_name_for(&p, &lcc_catalog::Catalog::new(), 1)
                        .trim_end_matches(".jpg")
                        .to_string(),
                    "rename" => expand("{title}", &p, 1).trim_end_matches(".NEF").to_string(),
                    "folder" => expand_folder("{title}", &p, 1).join("/"),
                    _ => crate::cmd::edit_in::edit_stem("{title}", &p),
                };
                assert_eq!(got, want, "{built} of {title:?}");
                let device = got.split('.').next().unwrap_or("").to_ascii_uppercase();
                assert!(
                    !got.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
                        && !got.chars().any(char::is_control)
                        && !got.starts_with(['.', ' '])
                        && !got.ends_with(['.', ' '])
                        && !matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "COM7" | "LPT9"),
                    "{built} of {title:?} gave {got:?}"
                );
            }
        }
    }

    /// A token repeated many times with a long value is cut at the expansion cap, not multiplied into gigabytes.
    #[test]
    fn token_expansion_stops_at_the_output_cap() {
        let mut p = sample_photo();
        p.meta.title = "é".repeat(100_000);
        let out = expand_tokens(&"{title}".repeat(10_000), &p, 1, 1);
        assert!(out.len() <= MAX_EXPANDED_BYTES && out.len() > MAX_EXPANDED_BYTES - 2, "{}", out.len());
        p.meta.title = "Harbour".into();
        assert_eq!(expand_tokens("a-{title}-b", &p, 1, 1), "a-Harbour-b");
    }

    /// A year or a month alone (`1983`, a scanned print's date) names and files a photo by the start
    /// of its period, as before the library kept such a date as stated (it read as 1 January).
    #[test]
    fn a_year_or_month_alone_names_and_files_by_the_start_of_its_period() {
        let mut p = sample_photo();
        for (captured, day) in [("1983", "1983-01-01"), ("1983-04", "1983-04-01")] {
            p.captured = Some(captured.into());
            let compact = day.replace('-', "");
            assert_eq!(expand_folder("{date:%Y}/{date:%Y%m%d}", &p, 1), vec!["1983".to_string(), compact.clone()], "{captured}");
            assert_eq!(expand("{date}-{name}", &p, 1), format!("{compact}-{}", expand("{name}", &p, 1)), "{captured}");
            assert_eq!(crate::import::Organize::ByDay.folders(&p), vec!["1983".to_string(), day.to_string()], "{captured}");
            assert_eq!(crate::import::Organize::ByMonth.folders(&p), vec!["1983".to_string(), day[..7].to_string()], "{captured}");
        }
    }

    /// Windows has no file id in std: two spellings of one file are the same file whichever is
    /// asked about first (a save after a partial rename saw `Trip.XMP` as a collision with the
    /// known `Trip.xmp`), and only the spelling on disk is listed.
    #[cfg(windows)]
    #[test]
    fn same_file_spellings_are_symmetric_on_windows() {
        let dir = std::env::temp_dir().join(format!("lc-same-file-spelling-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (real, alias, other) = (dir.join("Trip.xmp"), dir.join("Trip.XMP"), dir.join("other.xmp"));
        std::fs::write(&real, b"packet").unwrap();
        std::fs::write(&other, b"packet").unwrap();
        assert!(RealFs.same_file(&real, &alias) && RealFs.same_file(&alias, &real));
        assert!(!RealFs.same_file(&real, &other) && !RealFs.same_file(&other, &alias));
        assert!(RealFs.listed(&real) && !RealFs.listed(&alias));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A supplied catalog's file name may hold separators after the last dot: they never reach the
    /// new name, and an ordinary extension is kept as it is.
    #[test]
    fn a_hostile_extension_stays_out_of_the_path() {
        let mut p = sample_photo();
        for (name, want) in
            [("IMG.a/b", "IMG.a-b"), ("IMG.a\\b", "IMG.a-b"), ("IMG.a\0b", "IMG.a-b"), ("IMG./etc", "IMG.-etc"), ("IMG.C:R", "IMG.C-R")]
        {
            p.file_name = name.into();
            assert_eq!(expand("{name}", &p, 1), want, "{name:?}");
        }
    }

    /// Rename Photos and export both keep a catalog file name's extension inside one path segment, and by one rule
    /// ([`one_path_segment`]): the same hostile extensions come out the same (up to the replacement character each
    /// uses, `-` and `_`), and neither leaves a separator, a colon or a NUL in the name.
    #[test]
    fn rename_and_export_clean_a_hostile_extension_by_one_rule() {
        use crate::export::{ExportFormat, ExportOptions};
        let hostile = ["a/b", "a\\b", "a:b", "a\0b", "", "/", "\\", ":", "\0", "C:\\x", "é/ß", "x/../y", "/etc/passwd", "..", "a\u{301}:b", "CON:"];
        let export = ExportOptions { naming: "{name}".into(), format: ExportFormat::Original, ..Default::default() };
        for ext in hostile {
            let mut p = sample_photo();
            p.file_name = format!("IMG.{ext}");
            let renamed = expand("{name}", &p, 1);
            let exported = export.file_name_for(&p, &lcc_catalog::Catalog::new(), 1);
            for (who, name) in [("rename", &renamed), ("export", &exported)] {
                assert!(!name.contains(['/', '\\', ':', '\0']), "{who} {ext:?}: {name:?}");
            }
            // the stem is `IMG` in both (no `-` or `_` of its own), so the replacement is the only difference
            assert_eq!(renamed.replace('-', "_"), exported, "{ext:?}");
        }
        // the rule itself: the set, and the character put in its place
        assert_eq!(one_path_segment("a/b\\c:d\0e", '_'), "a_b_c_d_e");
        assert_eq!(one_path_segment("é-ß.x", '-'), "é-ß.x", "nothing else is touched");
        assert_eq!(one_path_segment("", '-'), "");
    }

    /// A folder entry that can't be read leaves a name not yet seen unknown, never absent.
    #[test]
    fn an_unreadable_entry_does_not_hide_a_listed_name() {
        use std::ffi::{OsStr, OsString};
        let name = OsStr::new("a.XMP");
        let entry = |n: &str| Ok(OsString::from(n));
        let unread = || Err(std::io::Error::other("unreadable entry"));
        assert_eq!(lists([entry("a.XMP")].into_iter(), name), Some(true));
        assert_eq!(lists([entry("a.xmp")].into_iter(), name), Some(false));
        assert_eq!(lists(std::iter::empty(), name), Some(false));
        assert_eq!(lists([unread(), entry("a.XMP")].into_iter(), name), Some(true));
        assert_eq!(lists([unread(), entry("b")].into_iter(), name), None);
        assert_eq!(lists([entry("b"), unread()].into_iter(), name), None);
    }

    /// The cross-volume copy check tells a mismatch from a failed read, and names a copy it can't
    /// remove.
    #[test]
    fn a_copy_that_fails_its_check_is_reported_for_what_it_is() {
        let b = Path::new("/share/a.raw");
        let removed = std::cell::Cell::new(0);
        let remove = |_: &Path| {
            removed.set(removed.get() + 1);
            Ok(())
        };
        assert!(check_copy(Ok(true), b, remove).is_ok());
        assert_eq!(removed.get(), 0, "a good copy stays");
        let message = check_copy(Ok(false), b, remove).unwrap_err().to_string();
        assert_eq!(message, "the copy at /share/a.raw did not match the original; the original was kept");
        let message = check_copy(Err(std::io::Error::other("timed out")), b, remove).unwrap_err().to_string();
        assert_eq!(message, "could not compare the copy at /share/a.raw with the original (timed out); the original was kept");
        assert_eq!(removed.get(), 2);
        let message = check_copy(Ok(false), b, |_| Err(std::io::Error::other("share went away"))).unwrap_err().to_string();
        assert!(message.ends_with("the copy could not be removed (share went away), so it may remain there"), "{message}");
    }

    /// The cross-volume move's check compares files chunk by chunk: equal files across several
    /// chunks, a difference in the last chunk, different lengths, a missing file.
    #[test]
    fn same_contents_compares_in_chunks() {
        let dir = std::env::temp_dir().join(format!("lc-same-contents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let big: Vec<u8> = (0..(2usize << 20) + 123).map(|i| (i % 251) as u8).collect();
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::write(&a, &big).unwrap();
        std::fs::write(&b, &big).unwrap();
        assert!(same_contents(&a, &b).unwrap());
        let mut other = big.clone();
        *other.last_mut().unwrap() ^= 1;
        std::fs::write(&b, &other).unwrap();
        assert!(!same_contents(&a, &b).unwrap());
        std::fs::write(&b, &big[..big.len() - 1]).unwrap();
        assert!(!same_contents(&a, &b).unwrap());
        std::fs::write(&a, b"").unwrap();
        std::fs::write(&b, b"").unwrap();
        assert!(same_contents(&a, &b).unwrap());
        assert!(same_contents(&a, &dir.join("missing")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A model volume: files by path with contents; case-insensitive (default APFS/NTFS) or
    /// case-sensitive (Linux, case-sensitive APFS). `fail` makes renames from a matching source fail.
    pub(crate) struct FakeFs {
        pub ci: bool,
        pub files: RefCell<Vec<(String, Vec<u8>)>>,
        pub fail: RefCell<Vec<String>>,
    }

    impl FakeFs {
        pub fn new(ci: bool, files: &[(&str, &str)]) -> FakeFs {
            FakeFs {
                ci,
                files: RefCell::new(files.iter().map(|(p, c)| (p.to_string(), c.as_bytes().to_vec())).collect()),
                fail: RefCell::new(Vec::new()),
            }
        }
        /// The model volume spells paths with `/`; the code under test joins them with the host's separator.
        fn norm(p: &Path) -> String {
            p.to_string_lossy().replace('\\', "/")
        }
        fn idx(&self, p: &Path) -> Option<usize> {
            let p = Self::norm(p);
            self.files.borrow().iter().position(|(f, _)| {
                // tests may push host-joined paths straight into `files`
                let f = f.replace('\\', "/");
                if self.ci { folded_path(&f) == folded_path(&p) } else { f == p }
            })
        }
        pub fn listing(&self) -> Vec<(String, String)> {
            let mut v: Vec<_> = self.files.borrow().iter().map(|(p, c)| (p.replace('\\', "/"), String::from_utf8_lossy(c).to_string())).collect();
            v.sort();
            v
        }
    }

    impl MoveFs for FakeFs {
        fn packet_version(&self, path: &Path) -> std::io::Result<PacketVersion> {
            let i = self.idx(path).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such packet"))?;
            self.files.borrow().get(i).map(|(_, bytes)| PacketVersion::of(bytes)).ok_or_else(|| std::io::Error::other("packet disappeared"))
        }
        fn exists(&self, p: &Path) -> bool {
            self.idx(p).is_some()
        }
        fn is_file(&self, p: &Path) -> bool {
            self.exists(p)
        }
        fn same_file(&self, a: &Path, b: &Path) -> bool {
            self.idx(a).is_some() && self.idx(a) == self.idx(b)
        }
        fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            if self.fail.borrow().iter().any(|f| Self::norm(a).contains(&f.replace('\\', "/"))) {
                return Err(std::io::Error::other("injected failure"));
            }
            if self.exists(b) {
                return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "exists"));
            }
            let i = self.idx(a).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"))?;
            self.files.borrow_mut()[i].0 = Self::norm(b);
            Ok(())
        }
        fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            if self.fail.borrow().iter().any(|f| Self::norm(a).contains(&f.replace('\\', "/"))) {
                return Err(std::io::Error::other("injected failure"));
            }
            if self.exists(b) {
                return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "exists"));
            }
            let i = self.idx(a).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"))?;
            let c = self.files.borrow()[i].1.clone();
            self.files.borrow_mut().push((Self::norm(b), c));
            Ok(())
        }
        fn remove_file(&self, p: &Path) -> std::io::Result<()> {
            let i = self.idx(p).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"))?;
            self.files.borrow_mut().remove(i);
            Ok(())
        }
        fn listed(&self, p: &Path) -> bool {
            let p = Self::norm(p);
            self.files.borrow().iter().any(|(f, _)| f.replace('\\', "/") == p)
        }
        fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
            let stem = Self::norm(&sidecar.with_extension(""));
            self.files.borrow().iter().map(|(f, _)| f.clone()).find(|f| {
                let p = Path::new(f);
                Self::norm(&p.with_extension("")) == stem && !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp"))
            })
        }
    }

    fn file_photo(id: u64, path: &str) -> Photo {
        let name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        // the host's separator, so `dir.join(name)` in the planner spells the same path the same way
        let path = path.replace('/', std::path::MAIN_SEPARATOR_STR);
        Photo::new(PhotoId(id), Source::File { path }, &name, "JPG", 1, 1, "2026-01-01T00:00:00")
    }

    /// Compare the unfinished operation and every observed packet after partial progress.
    /// Companion order is incidental; paths and recorded content versions are exact.
    pub(crate) fn assert_repair_packets(actual: &SidecarMove, unfinished: &SidecarMove, packets: &[(PathBuf, &[u8])]) {
        let mut expected = unfinished.clone();
        expected.companions =
            packets.iter().map(|(path, bytes)| RetainedPacket { path: path.clone(), version: Some(PacketVersion::of(bytes)) }).collect();
        let mut actual = actual.clone();
        actual.companions.sort_by(|a, b| a.path.cmp(&b.path));
        expected.companions.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(actual, expected);
    }

    #[test]
    fn folder_moves_repair_retained_sidecars_before_changing_paths() {
        for command in ["folder.rename", "folder.move"] {
            for queue in ["pending", "undo", "redo"] {
                for (naming, copied) in [(SidecarNaming::Stem, false), (SidecarNaming::Full, false), (SidecarNaming::Stem, true)] {
                    let root = crate::tests_xmp::temp_dir("folder-sidecar-repair");
                    let from = root.join("Trip");
                    std::fs::create_dir_all(&from).unwrap();
                    let photo = from.join("b.jpg");
                    std::fs::write(&photo, b"Photo bytes").unwrap();
                    let old_sidecar = crate::sidecar::sidecar_path(&from.join("a.jpg").to_string_lossy(), naming);
                    let sidecar = crate::sidecar::sidecar_path(&photo.to_string_lossy(), naming);
                    std::fs::write(&old_sidecar, b"Retained edits").unwrap();
                    // An ordinary occupied destination must block repair without replacing its bytes.
                    std::fs::write(&sidecar, b"Other edits").unwrap();
                    let mut s = Session::new();
                    s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, &photo.to_string_lossy())) }).unwrap();
                    if copied {
                        let sibling = from.join("a.raw");
                        std::fs::write(&sibling, b"Shared original").unwrap();
                        s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(2, &sibling.to_string_lossy())) }).unwrap();
                    }
                    s.commit("Rating", Op::SetRating { id: PhotoId(1), rating: 3 }).unwrap();
                    if queue == "redo" {
                        s.undo_step().unwrap();
                    }
                    let repair = SidecarMove {
                        from: old_sidecar.clone(),
                        to: sidecar.clone(),
                        copied,
                        companions: vec![RetainedPacket { path: old_sidecar.clone(), version: Some(RealFs.packet_version(&old_sidecar).unwrap()) }],
                    };
                    match queue {
                        "undo" => s.undo.last_mut().unwrap().retry_sidecars.push(repair),
                        "redo" => s.redo.last_mut().unwrap().retry_sidecars.push(repair),
                        _ => s.pending_sidecar_repairs.push(repair),
                    }
                    let params = if command == "folder.rename" {
                        serde_json::json!({"path": from, "name": "Holiday"})
                    } else {
                        serde_json::json!({"path": from, "into": root.join("Archive")})
                    };
                    let to = if command == "folder.rename" { root.join("Holiday") } else { root.join("Archive").join("Trip") };
                    let before = s.catalog.to_snapshot();
                    let history = (s.undo.len(), s.redo.len());
                    assert!(s.execute(command, &params).is_err());
                    assert!(from.is_dir() && !to.exists());
                    assert_eq!(s.catalog.to_snapshot(), before);
                    assert_eq!((s.undo.len(), s.redo.len()), history);
                    assert_eq!(std::fs::read(&old_sidecar).unwrap(), b"Retained edits");
                    assert_eq!(std::fs::read(&sidecar).unwrap(), b"Other edits");
                    std::fs::remove_file(&sidecar).unwrap();
                    s.execute(command, &params).unwrap();
                    assert!(s.pending_sidecar_repairs.is_empty());
                    assert!(s.undo.iter().chain(&s.redo).all(|e| e.retry_sidecars.is_empty()));
                    let moved_sidecar = to.join(sidecar.file_name().unwrap());
                    assert_eq!(std::fs::read(&moved_sidecar).unwrap(), b"Retained edits");
                    assert_eq!(to.join(old_sidecar.file_name().unwrap()).exists(), copied);
                    for (step, current) in [("edit.undo", &from), ("edit.redo", &to)] {
                        s.execute(step, &serde_json::json!({})).unwrap();
                        assert_eq!(
                            s.catalog.photo(PhotoId(1)).unwrap().source,
                            Source::File { path: current.join("b.jpg").to_string_lossy().into_owned() }
                        );
                        assert_eq!(std::fs::read(current.join(sidecar.file_name().unwrap())).unwrap(), b"Retained edits");
                        assert_eq!(current.join(old_sidecar.file_name().unwrap()).exists(), copied);
                    }
                    // Explicit IDs choose targets after the command's selection gate.
                    s.execute("library.select", &serde_json::json!({"ids": [1], "active": 1})).unwrap();
                    s.execute("photo.rename", &serde_json::json!({"ids": [1], "template": "Latest"})).unwrap();
                    s.execute("edit.undo", &serde_json::json!({})).unwrap();
                    assert!(to.join("b.jpg").is_file());
                    assert_eq!(std::fs::read(&moved_sidecar).unwrap(), b"Retained edits");
                    s.execute("edit.redo", &serde_json::json!({})).unwrap();
                    assert!(to.join("Latest.jpg").is_file());
                    let final_sidecar = crate::sidecar::sidecar_path(&to.join("Latest.jpg").to_string_lossy(), naming);
                    assert_eq!(std::fs::read(final_sidecar).unwrap(), b"Retained edits");
                    std::fs::remove_dir_all(root).unwrap();
                }
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn mixed_separator_noop_rename_preserves_files_catalog_and_undo() {
        let fs = FakeFs::new(true, &[("N:/photos/IMG.jpg", "image"), ("N:/photos/IMG.xmp", "edits"), ("N:/photos/other.jpg", "other")]);
        // Any attempt to move the unchanged photo (including rollback) must fail.
        fs.fail.borrow_mut().push("IMG".into());
        let mut s = Session::new();
        // spelled with `/` on purpose (not `file_photo`, which uses the host's separator)
        for (id, path) in [(1, "N:/photos/IMG.jpg"), (2, "N:/photos/other.jpg")] {
            let name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let photo = Photo::new(PhotoId(id), Source::File { path: path.into() }, &name, "JPG", 1, 1, "2026-01-01T00:00:00");
            s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        let before = fs.listing();
        let plans = s.plan_rename_with(&fs, &[PhotoId(1)], "{name}", 1);
        assert_ne!(plans[0].from_path, plans[0].to_path, "fixture exercises different separator spelling");
        assert_eq!(s.apply_rename_with(&fs, &plans).unwrap(), 0);
        assert_eq!(fs.listing(), before);
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path: "N:/photos/IMG.jpg".into() });
        assert!(s.undo.is_empty());
        move_file_with(&fs, "N:/photos/IMG.jpg", "N:/photos\\IMG.jpg").unwrap();
        let separator_only = Op::SetFile { id: PhotoId(1), file_name: "IMG.jpg".into(), source: Source::File { path: "N:/photos\\IMG.jpg".into() } };
        assert!(s.file_moves(&separator_only, true).is_empty());

        // A batch may combine that no-op with a genuine rename, without touching IMG or its sidecar.
        let mut batch = plans;
        batch.extend(s.plan_rename_with(&fs, &[PhotoId(2)], "renamed", 1));
        assert_eq!(s.apply_rename_with(&fs, &batch).unwrap(), 1);
        assert_eq!(
            fs.listing(),
            vec![
                ("N:/photos/IMG.jpg".into(), "image".into()),
                ("N:/photos/IMG.xmp".into(), "edits".into()),
                ("N:/photos/renamed.jpg".into(), "other".into())
            ]
        );
        let undo = &s.undo.last().unwrap().op;
        let moves = s.file_moves_of(s.undo.last().unwrap());
        assert_eq!(moves.len(), 1);
        assert_eq!(Path::new(&moves[0].1), Path::new("N:/photos/other.jpg"));
        move_all(&fs, &moves).unwrap();
        s.catalog.apply(undo.clone()).unwrap();
        assert_eq!(fs.listing(), before);
    }

    /// On a case-insensitive volume (Windows, macOS) `a.XMP` answers for `a.xmp`: the sidecars
    /// move by the spelling the folder lists, so they keep their extension's case.
    #[test]
    fn sidecars_move_by_their_listed_spelling_on_case_insensitive_volumes() {
        let fs = FakeFs::new(true, &[("/p/a.jpg", "photo"), ("/p/a.xmp", "stem"), ("/p/a.jpg.XMP", "full")]);
        move_file_with(&fs, "/p/a.jpg", "/p/Trip.jpg").unwrap();
        assert_eq!(
            fs.listing(),
            vec![("/p/Trip.jpg".into(), "photo".into()), ("/p/Trip.jpg.XMP".into(), "full".into()), ("/p/Trip.xmp".into(), "stem".into())]
        );
    }

    /// Issue #95: a case-only rename is a real change on a case-insensitive volume and never
    /// replaces a different file that differs only by case on a case-sensitive one.
    #[test]
    fn a_stuck_exists_check_ends_with_a_readable_error() {
        let mut s = Session::new();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/p/IMG_1.JPG")) }).unwrap();
        let fs = FakeFs::new(false, &[("/p/IMG_1.JPG", "x")]);
        let photos = rename_photos(&s.catalog, &[PhotoId(1)]);
        // every name is "taken": the search must stop
        let plans = plan_rename_core(&photos, "Trip", 1, &|_| true, &fs);
        assert!(plans[0].problem.as_deref().is_some_and(|p| p.contains("No free name")), "{plans:?}");
        let err = s.apply_rename_with(&fs, &plans).unwrap_err().to_string();
        assert!(err.contains("No free name"), "{err}");
    }

    #[test]
    fn case_only_renames_never_replace_another_file() {
        // case-sensitive: IMG_1.JPG and img_1.JPG are two photos
        let fs = FakeFs::new(false, &[("/p/IMG_1.JPG", "first"), ("/p/img_1.JPG", "second"), ("/p/IMG_1.xmp", "sc1"), ("/p/img_1.xmp", "sc2")]);
        assert!(move_file_with(&fs, "/p/IMG_1.JPG", "/p/img_1.JPG").unwrap_err().message.contains("already exists"));
        assert_eq!(fs.listing().len(), 4);
        assert!(fs.listing().contains(&("/p/img_1.JPG".into(), "second".into())));
        // the planner picks a free name instead
        let mut s = Session::new();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/p/IMG_1.JPG")) }).unwrap();
        let plans = s.plan_rename_with(&fs, &[PhotoId(1)], "img_1", 1);
        assert_eq!(plans[0].to, "img_1-1.JPG");
        move_file_with(&fs, "/p/IMG_1.JPG", plans[0].to_path.as_deref().unwrap()).unwrap();
        assert_eq!(
            fs.listing(),
            vec![
                ("/p/img_1-1.JPG".into(), "first".into()),
                ("/p/img_1-1.xmp".into(), "sc1".into()),
                ("/p/img_1.JPG".into(), "second".into()),
                ("/p/img_1.xmp".into(), "sc2".into())
            ]
        );
        // case-sensitive, target free: a plain rename
        let fs = FakeFs::new(false, &[("/p/IMG_2.JPG", "x")]);
        move_file_with(&fs, "/p/IMG_2.JPG", "/p/img_2.JPG").unwrap();
        assert_eq!(fs.listing(), vec![("/p/img_2.JPG".into(), "x".into())]);

        // case-insensitive: the "existing" target is the photo itself → renamed via a temp name
        let fs = FakeFs::new(true, &[("/p/IMG_1.JPG", "first"), ("/p/IMG_1.xmp", "sc1")]);
        let mut s = Session::new();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(1, "/p/IMG_1.JPG")) }).unwrap();
        let plans = s.plan_rename_with(&fs, &[PhotoId(1)], "img_1", 1);
        assert_eq!(plans[0].to, "img_1.JPG", "not a collision with itself");
        move_file_with(&fs, "/p/IMG_1.JPG", "/p/img_1.JPG").unwrap();
        assert_eq!(fs.listing(), vec![("/p/img_1.JPG".into(), "first".into()), ("/p/img_1.xmp".into(), "sc1".into())]);
        // case-insensitive, another file under another name: still a collision
        let fs = FakeFs::new(true, &[("/p/A.JPG", "a"), ("/p/b.JPG", "b")]);
        assert!(move_file_with(&fs, "/p/A.JPG", "/p/B.JPG").is_err());
    }

    /// On a case-insensitive volume (Windows, macOS) `a.XMP` answers for `a.xmp`: a renamed
    /// photo's sidecars keep the spelling they have on disk, and a failure on the real spelling
    /// is the one reported and queued.
    #[test]
    fn case_insensitive_renames_keep_each_sidecars_spelling() {
        let fs = FakeFs::new(true, &[("/p/a.jpg", "A"), ("/p/a.xmp", "stem"), ("/p/a.jpg.XMP", "full"), ("/p/b.jpg", "B"), ("/p/b.Xmp", "mixed")]);
        move_file_with(&fs, "/p/a.jpg", "/p/c.jpg").unwrap();
        move_file_with(&fs, "/p/b.jpg", "/p/d.jpg").unwrap();
        assert_eq!(
            fs.listing(),
            vec![
                ("/p/c.jpg".into(), "A".into()),
                ("/p/c.jpg.XMP".into(), "full".into()),
                ("/p/c.xmp".into(), "stem".into()),
                ("/p/d.jpg".into(), "B".into()),
                ("/p/d.xmp".into(), "mixed".into())
            ]
        );
        // the move of the sidecar's real spelling is the one attempted (and here fails): the photo
        // goes back and nothing changed
        let before = fs.listing();
        *fs.fail.borrow_mut() = vec!["/p/c.xmp".into()];
        let e = move_file_with(&fs, "/p/c.jpg", "/p/a.jpg").unwrap_err();
        assert!(e.message.replace('\\', "/").contains("rename /p/c.xmp: injected failure"), "{e}");
        assert!(!e.moved && e.pending_sidecars.is_empty());
        assert_eq!(fs.listing(), before);
    }

    /// Issue #105: a rollback that fails is reported, and the library follows the files that kept
    /// their new names (an undoable partial rename), so nothing goes missing.
    #[test]
    fn failed_rollbacks_are_reported_and_followed() {
        let fs = FakeFs::new(false, &[("/p/a.jpg", "A"), ("/p/a.xmp", "As"), ("/p/b.jpg", "B"), ("/p/c.jpg", "C")]);
        let mut s = Session::new();
        for (i, f) in ["/p/a.jpg", "/p/b.jpg", "/p/c.jpg"].iter().enumerate() {
            s.catalog.apply(Op::AddPhoto { photo: Box::new(file_photo(i as u64 + 1, f)) }).unwrap();
        }
        let ids = [PhotoId(1), PhotoId(2), PhotoId(3)];
        let plans = s.plan_rename_with(&fs, &ids, "Trip-{seq}", 1);
        // c can't be renamed (the share went away), and neither can Trip-1 be moved back
        fs.fail.borrow_mut().extend(["c.jpg".to_string(), "Trip-1".to_string()]);
        let err = s.apply_rename_with(&fs, &plans).unwrap_err().to_string().replace('\\', "/");
        assert!(err.contains("rename /p/c.jpg"), "{err}");
        assert!(err.contains("/p/Trip-1.jpg could not be moved back"), "{err}");
        assert!(err.contains("/p/a.jpg → /p/Trip-1.jpg"), "lists what stayed renamed: {err}");
        assert_eq!(
            fs.listing(),
            vec![
                ("/p/Trip-1.jpg".into(), "A".into()),
                ("/p/Trip-1.xmp".into(), "As".into()),
                ("/p/b.jpg".into(), "B".into()),
                ("/p/c.jpg".into(), "C".into())
            ]
        );
        // the catalog matches the disk
        let path = |s: &Session, id: u64| match &s.catalog.photo(PhotoId(id)).unwrap().source {
            Source::File { path } => path.replace('\\', "/"),
            Source::Demo { .. } => String::new(),
        };
        assert_eq!(path(&s, 1), "/p/Trip-1.jpg");
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().file_name, "Trip-1.jpg");
        assert_eq!((path(&s, 2), path(&s, 3)), ("/p/b.jpg".into(), "/p/c.jpg".into()));
        assert_eq!(s.undo.last().map(|e| e.label.as_str()), Some("Rename 1 Photo (partly)"));

        // a sidecar that won't move, and a file that won't go back: the file keeps its new name
        // with the sidecars that did move, and says so
        let fs = FakeFs::new(false, &[("/p/d.jpg", "D"), ("/p/d.xmp", "Ds"), ("/p/d.jpg.xmp", "Df")]);
        fs.fail.borrow_mut().extend(["d.jpg.xmp".to_string(), "/p/e.jpg".to_string()]);
        let e = move_file_with(&fs, "/p/d.jpg", "/p/e.jpg").unwrap_err();
        assert!(e.moved, "{e}");
        assert!(e.message.replace('\\', "/").contains("it is now /p/e.jpg with its sidecar /p/e.xmp"), "{e}");
        assert_eq!(fs.listing(), vec![("/p/d.jpg.xmp".into(), "Df".into()), ("/p/e.jpg".into(), "D".into()), ("/p/e.xmp".into(), "Ds".into())]);
        // … and when the file does go back, its sidecars follow it
        let fs = FakeFs::new(false, &[("/p/d.jpg", "D"), ("/p/d.xmp", "Ds"), ("/p/d.jpg.xmp", "Df")]);
        fs.fail.borrow_mut().push("d.jpg.xmp".to_string());
        let e = move_file_with(&fs, "/p/d.jpg", "/p/e.jpg").unwrap_err();
        assert!(!e.moved);
        assert_eq!(fs.listing().len(), 3);
        assert!(fs.listing().iter().all(|(p, _)| p.starts_with("/p/d.")));
    }

    #[test]
    fn pending_sidecars_preserve_shared_copies_and_do_not_repeat_case_aliases() {
        // These are synthetic volume semantics; no host driver or OS runtime is involved.
        for ci in [false, true] {
            let fs = FakeFs::new(ci, &[("/p/a.CR3", "Raw"), ("/p/a.JPG", "Jpeg"), ("/p/a.XMP", "Shared edits"), ("/p/a.CR3.XMP", "Raw edits")]);
            fs.fail.borrow_mut().extend(["/p/a.XMP".into(), "/p/b.CR3".into()]);
            let mut error = move_file_with(&fs, "/p/a.CR3", "/p/b.CR3").unwrap_err();
            assert!(error.moved);
            assert_eq!(error.pending_sidecars.len(), 2);
            assert!(error.pending_sidecars[0].copied);
            assert!(!error.pending_sidecars[1].copied);
            fs.fail.borrow_mut().clear();
            retry_sidecars(&fs, &mut error.pending_sidecars).unwrap();
            assert!(error.pending_sidecars.is_empty());
            assert_eq!(
                fs.listing(),
                vec![
                    ("/p/a.JPG".into(), "Jpeg".into()),
                    ("/p/a.XMP".into(), "Shared edits".into()),
                    ("/p/b.CR3".into(), "Raw".into()),
                    ("/p/b.CR3.XMP".into(), "Raw edits".into()),
                    ("/p/b.XMP".into(), "Shared edits".into()),
                ]
            );
        }
    }

    /// Issue #92 (comment): renaming one of `IMG_1.CR3` + `IMG_1.JPG` copies their shared
    /// `IMG_1.xmp` instead of taking it away from the other; the last one renamed takes it.
    #[test]
    fn shared_stem_sidecar_is_copied_not_taken() {
        let fs = FakeFs::new(false, &[("/p/IMG_1.CR3", "raw"), ("/p/IMG_1.JPG", "jpg"), ("/p/IMG_1.xmp", "shared"), ("/p/IMG_1.CR3.xmp", "own")]);
        move_file_with(&fs, "/p/IMG_1.CR3", "/p/Trip_1.CR3").unwrap();
        assert_eq!(
            fs.listing(),
            vec![
                ("/p/IMG_1.JPG".into(), "jpg".into()),
                ("/p/IMG_1.xmp".into(), "shared".into()),
                ("/p/Trip_1.CR3".into(), "raw".into()),
                ("/p/Trip_1.CR3.xmp".into(), "own".into()),
                ("/p/Trip_1.xmp".into(), "shared".into()),
            ]
        );
        // the JPEG is the last one using it: it moves
        move_file_with(&fs, "/p/IMG_1.JPG", "/p/Trip_2.JPG").unwrap();
        assert!(fs.listing().contains(&("/p/Trip_2.xmp".into(), "shared".into())));
        assert!(!fs.exists(Path::new("/p/IMG_1.xmp")));
        // a failure after the copy removes the copy and keeps the original
        let fs = FakeFs::new(false, &[("/p/A.CR3", "raw"), ("/p/A.JPG", "jpg"), ("/p/A.xmp", "shared"), ("/p/A.CR3.xmp", "own")]);
        fs.fail.borrow_mut().push("A.CR3.xmp".into());
        assert!(move_file_with(&fs, "/p/A.CR3", "/p/B.CR3").is_err());
        assert_eq!(fs.listing().len(), 4);
        assert!(fs.listing().contains(&("/p/A.xmp".into(), "shared".into())) && !fs.exists(Path::new("/p/B.xmp")));
    }

    /// Issue #95 on the real disk, whichever kind of volume the temp folder is on.
    #[test]
    fn case_only_rename_on_disk() {
        let dir = std::env::temp_dir().join(format!("lc-rename-case-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (upper, lower) = (dir.join("IMG_1.JPG"), dir.join("img_1.JPG"));
        std::fs::write(&upper, b"first").unwrap();
        let case_sensitive = !lower.exists();
        let p = |q: &Path| q.to_string_lossy().to_string();
        if case_sensitive {
            std::fs::write(&lower, b"second").unwrap();
            assert!(move_file(&p(&upper), &p(&lower)).is_err());
            assert_eq!(std::fs::read(&lower).unwrap(), b"second");
            assert_eq!(std::fs::read(&upper).unwrap(), b"first");
        } else {
            move_file(&p(&upper), &p(&lower)).unwrap();
            let names: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
            assert_eq!(names, vec!["img_1.JPG".to_string()]);
            assert_eq!(std::fs::read(&lower).unwrap(), b"first");
        }
        // a plain rename never replaces
        std::fs::write(dir.join("other.JPG"), b"other").unwrap();
        assert!(move_file(&p(&dir.join("other.JPG")), &p(&lower)).is_err());
        assert_eq!(std::fs::read(dir.join("other.JPG")).unwrap(), b"other");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_templates_stay_inside_the_destination() {
        let mut p = sample_photo();
        assert_eq!(expand_folder("{date:%Y}/{date:%Y%m%d}", &p, 1), vec!["2026", "20260114"]);
        assert_eq!(expand_folder("{date:%Y}\\{date:%Y-%m}", &p, 1), vec!["2026", "2026-01"], "backslash separates too");
        assert_eq!(expand_folder("{date:%Y}/{date:%B}", &p, 1), vec!["2026", "January"]);
        assert_eq!(expand_folder("{date:%Y}/{date:%m %b}", &p, 1), vec!["2026", "01 Jan"]);
        // metadata can't add levels or climb out
        p.meta.camera = "../../etc/x".into();
        p.meta.title = "..".into();
        assert_eq!(expand_folder("{camera}/{title}/{date:%Y}", &p, 1), vec!["-..-etc-x", "unknown", "2026"]);
        p.meta.camera = "C:\\Windows".into();
        assert_eq!(expand_folder("{camera}", &p, 1), vec!["C--Windows"]);
        // missing metadata → `unknown`; missing capture time → the import time
        p.meta.camera.clear();
        p.captured = None;
        assert_eq!(expand_folder("{camera}//{date:%Y%m%d}", &p, 1), vec!["unknown", "20260120"]);
        for bad in ["", "  ", "/abs/{date}", "\\\\server\\x", "C:/x", "c:x", "~/x", "../{date}", "{date}/../x", "a/./b", "{date:%Y}/.."] {
            assert!(folder_template_error(bad).is_some(), "{bad:?} should be rejected");
        }
        for ok in ["{date:%Y}/{date:%Y%m%d}", "Trips/{camera}", "{date}", "a//b"] {
            assert_eq!(folder_template_error(ok), None, "{ok:?}");
        }
        // even unchecked, rejected levels are skipped rather than followed
        assert_eq!(expand_folder("/../{date:%Y}/./x", &p, 1), vec!["2026", "x"]);
    }

    /// The help lists exactly what `expand_tokens` understands: every listed tag (and alias) is
    /// replaced, never left literal, and the help's examples match the documented behaviour.
    #[test]
    fn token_help_matches_the_implementation() {
        let p = sample_photo();
        for t in TOKENS {
            for tag in std::iter::once(&t.tag).chain(t.aliases) {
                let v = expand_tokens(tag, &p, 1, 1);
                assert!(!v.contains('{'), "{tag} is not a known token (expanded to {v:?})");
                assert!(!token_example(tag).is_empty(), "{tag}: the sample photo should give an example");
            }
        }
        assert_eq!(token_example("{seq:3}"), "001");
        assert_eq!(token_example("{date}"), "20260114");
        assert_eq!(token_example("{date:%Y%m%d_%H%M%S}"), "20260114_055848");
        assert_eq!(token_example("{ext}"), "CR3");
        assert_eq!(expand("{date:%Y%m%d_%H%M%S}_{seq:3}", &p, 1), "20260114_055848_001.CR3");
        for (d, _) in DATE_DIRECTIVES {
            let v = format_date("2026-01-14T05:58:48", d);
            assert!(!v.contains('%') || *d == "%%", "{d} is not a known directive");
        }
        assert_eq!(format_date("2026-09-30T14:05:00", "%B %b"), "September Sep");
        assert_eq!(format_date("2026-12-01T00:00:00", "%d %B %Y"), "01 December 2026");
        // a month that isn't 01–12 gives no name instead of panicking
        for bad in ["2026-00-01", "2026-13-01", "2026-x", "", "2026-é1-01"] {
            assert_eq!(format_date(bad, "%B|%b"), "|", "{bad:?}");
        }
        assert_eq!(unknown_tokens("{date}_{camra}-{seq:2}{x}{camra}"), vec!["{camra}".to_string(), "{x}".to_string()]);
        assert!(unknown_tokens("{name}{ext}{date:%Y}").is_empty());
        let json = token_help_json();
        assert_eq!(json["tokens"].as_array().unwrap().len(), TOKENS.len());
        assert_eq!(json["tokens"][0]["example"], "IMG_0042");
        // the command descriptions that list the tokens list all of them
        for id in ["photo.rename", "photo.renamePreview", "library.import"] {
            let spec = crate::cmd::command_specs().iter().find(|c| c.id == id).unwrap();
            for t in TOKENS.iter().filter(|t| !t.tag.contains(':')) {
                assert!(spec.params.contains(t.tag), "{id} does not mention {}", t.tag);
            }
        }
    }

    /// The Export dialog's tag help is one table with `{custom}` in it, expanded as an export expands (a bare `{seq}`
    /// has 3 digits), with its own notes, and its unknown-tag check knows `{custom}` (FX-225). Rename keeps its own
    /// table, where `{custom}` is not a token.
    #[test]
    fn export_tag_help_is_one_table_that_has_custom() {
        let export = TemplateKind::Export;
        let tokens = export.tokens();
        assert_eq!(tokens.len(), TOKENS.len() + EXPORT_ONLY_TOKENS.len());
        assert_eq!(TemplateKind::Rename.tokens(), TOKENS);
        assert!(tokens.last().is_some_and(|t| t.tag.starts_with("{text:")), "the text tag stays last");
        assert_eq!(tokens.iter().filter(|t| t.tag == "{custom}").count(), 1);
        for t in &tokens {
            for tag in std::iter::once(&t.tag).chain(t.aliases) {
                let v = export.example(tag);
                assert!(!v.contains('{') && !v.is_empty(), "{tag} is not an export token (example {v:?})");
            }
        }
        assert_eq!(export.example("{custom}"), "Gallery");
        assert_eq!((export.example("{seq}"), TemplateKind::Rename.example("{seq}")), ("001".to_string(), "1".to_string()));
        assert_eq!(token_example("{seq:3}"), export.example("{seq:3}"));
        // the unknown-tag check: `{custom}` is known to export, a typo is not, and Rename Photos still lists `{custom}`
        assert!(export.unknown_tokens("{custom}-{seq:1}").is_empty());
        assert_eq!(export.unknown_tokens("{custom}{camra}{Custom}{camra}"), vec!["{camra}".to_string()]);
        assert_eq!(TemplateKind::Rename.unknown_tokens("{custom}"), vec!["{custom}".to_string()]);
        assert_eq!(unknown_tokens("{custom}"), vec!["{custom}".to_string()]);
        // the notes say what export does: `_`, a numbering from -2, the length cut, the format's extension
        let notes = export.notes().join(" ");
        assert!(notes.contains("become _") && notes.contains("-2, -3") && notes.contains(&MAX_NAME_BYTES.to_string()), "{notes}");
        assert!(!notes.contains("always added") && !notes.contains("become -") && !notes.contains("-1, -2"), "{notes}");
        assert_eq!(TemplateKind::Rename.notes(), TEMPLATE_NOTES);
    }

    #[test]
    fn templates() {
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 1 }, "IMG_0042.CR2", "CR2", 1, 1, "2026-01-01T00:00:00");
        p.captured = Some("2026-09-30T14:05:09".into());
        p.meta.camera = "Model X/2".into();
        p.meta.title = "Sunset: beach".into();
        assert_eq!(expand("{name}", &p, 1), "IMG_0042.CR2");
        assert_eq!(expand("Trip-{seq:3}", &p, 7), "Trip-007.CR2");
        assert_eq!(expand("{date}_{name}", &p, 1), "20260930_IMG_0042.CR2");
        assert_eq!(expand("{date:%Y-%m-%d %H.%M.%S}", &p, 1), "2026-09-30 14.05.09.CR2");
        assert_eq!(expand("{camera} {title}", &p, 1), "Model X-2 Sunset- beach.CR2");
        assert_eq!(expand("{unknown}-{seq}", &p, 12), "{unknown}-12.CR2");
        assert_eq!(expand("  ", &p, 1), "IMG_0042.CR2", "empty template keeps the name");
        assert_eq!(expand("../{name}", &p, 1), "-IMG_0042.CR2", "no path components");
    }

    #[test]
    fn number_folder_and_metadata_tokens() {
        let path = std::path::Path::new("shoots").join("2026-09 Coast").join("DSC_0815.NEF");
        let mut p = Photo::new(PhotoId(1), Source::File { path: path.to_string_lossy().into() }, "DSC_0815.NEF", "NEF", 1, 1, "2026-01-01T00:00:00");
        p.meta.lens = "24-70mm F2.8".into();
        p.meta.iso = Some(400);
        p.meta.creator = "A. Person".into();
        p.rating = 4;
        assert_eq!(expand("{folder}_{num}", &p, 1), "2026-09 Coast_0815.NEF");
        assert_eq!(expand("{rating}star-{iso}-{lens}-{creator}", &p, 1), "4star-400-24-70mm F2.8-A. Person.NEF");
        // no number at the end of the name / no folder: empty
        p.file_name = "beach.NEF".into();
        p.source = Source::Demo { scene: 0 };
        assert_eq!(expand("{folder}{name}{num}", &p, 1), "beach.NEF");
        // a bare {seq} is padded to the caller's width
        assert_eq!(expand_tokens("{seq}|{seq:2}", &p, 7, 3), "007|07");
    }

    /// The metadata fields the library stores are file-name tags (issue #1584): every new token
    /// expands from its field, the technical ones name files (no slash), and a missing field
    /// leaves an empty gap.
    #[test]
    fn metadata_tokens_name_files_from_the_stored_fields() {
        let p = sample_photo();
        assert_eq!(expand_tokens("{caption}|{headline}|{category}", &p, 1, 1), "The ferry leaves at dawn.|First light on the pier|TRA");
        assert_eq!(expand_tokens("{keywords}", &p, 1, 1), "harbour dawn");
        assert_eq!(expand_tokens("{copyright}|{job_title}", &p, 1, 1), "© 2026 Ann Lee|Photographer");
        assert_eq!(expand_tokens("{location}|{city}|{state}|{country}", &p, 1, 1), "South Pier|Fleetwood|Lancashire|England");
        assert_eq!(expand_tokens("{serial}", &p, 1, 1), "0123456789");
        assert_eq!(
            expand_tokens("{alt_text}|{extended_description}|{description_writer}", &p, 1, 1),
            "A fishing boat at the pier at dawn|A red-hulled fishing boat moored at South Pier, Fleetwood, in first light.|A. Lee"
        );
        // the technical tokens keep file names usable (an f/ would become a - in every name)
        assert_eq!(expand_tokens("{shutter}|{aperture}|{focal}", &p, 1, 1), "1/250|8|24mm");
        let mut q = sample_photo();
        q.meta.aperture = Some(2.8);
        q.meta.focal_mm = Some(24.5);
        assert_eq!(expand_tokens("{aperture}|{focal}", &q, 1, 1), "2.8|24mm");
        assert_eq!(expand("SKU-{keywords}", &q, 1), "SKU-harbour dawn.CR3");
        // a field the photo doesn't have leaves an empty gap, and empty keeps the name
        let mut empty = sample_photo();
        empty.meta = Default::default();
        assert_eq!(expand_tokens("{caption}|{serial}|{aperture}|{focal}", &empty, 1, 1), "|||");
        assert_eq!(expand("{caption}", &empty, 1), "IMG_0042.CR3");
    }

    /// `{seq:N}` pads to at most 9 digits whatever N a template asks for (a template can come from a preset file, a
    /// script or MCP): at, just below and just above the cap, a caller width past it, and widths that would need
    /// gigabytes. The huge widths come last, so an uncapped width fails on the small ones before allocating.
    #[test]
    fn a_sequence_width_is_capped_at_nine_digits() {
        let p = Photo::new(PhotoId(1), Source::Demo { scene: 1 }, "IMG_0042.CR2", "CR2", 1, 1, "2026-01-01T00:00:00");
        for tok in ["seq", "n", "SEQ"] {
            assert_eq!(expand_tokens(&format!("{{{tok}:8}}"), &p, 7, 1), "00000007", "{tok}: below the cap");
            assert_eq!(expand_tokens(&format!("{{{tok}:9}}"), &p, 7, 1), "000000007", "{tok}: at the cap");
            assert_eq!(expand_tokens(&format!("{{{tok}:10}}"), &p, 7, 1), "000000007", "{tok}: above the cap");
            assert_eq!(expand_tokens(&format!("{{{tok}}}"), &p, 7, 12), "000000007", "{tok}: the caller's width is capped too");
            // a number wider than the cap is written whole, never cut
            assert_eq!(expand_tokens(&format!("{{{tok}:10}}"), &p, 12_345_678_901, 1), "12345678901", "{tok}: a long number");
            for huge in ["1000", "4000000000", "18446744073709551615"] {
                assert_eq!(expand_tokens(&format!("{{{tok}:{huge}}}"), &p, 7, 1), "000000007", "{tok}:{huge}");
            }
        }
        // repeated, the token still stays within the cap per use
        let many = "{seq:4000000000}".repeat(1000);
        assert_eq!(expand_tokens(&many, &p, 7, 1), "000000007".repeat(1000));
    }
}

#[cfg(all(test, unix))]
mod open_regular_tests {
    use super::open_regular;

    #[test]
    fn a_link_swapped_in_after_the_check_is_not_followed() {
        let dir = std::env::temp_dir().join(format!("open-regular-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (file, other, link) = (dir.join("a.xmp"), dir.join("secret"), dir.join("link.xmp"));
        std::fs::write(&file, b"x").unwrap();
        std::fs::write(&other, b"secret").unwrap();
        let checked = std::fs::symlink_metadata(&file).unwrap();
        assert!(open_regular(&file, &checked).is_ok());
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&other, &link).unwrap();
        std::fs::rename(&link, &file).unwrap();
        assert!(open_regular(&file, &checked).is_err(), "the link's target must not be opened");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
