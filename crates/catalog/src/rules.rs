//! Smart-album rule engine: `{field, op, value}` conditions with nested `all`/`any`/`none` groups.
//! Text is case-insensitive; dates are ISO prefixes; relative dates ("last N ...") use [`now`].

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Catalog, Photo, QualityScan, Source};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Match {
    #[default]
    All,
    Any,
    None,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RuleSet {
    #[serde(default, rename = "match")]
    pub mode: Match,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Rule {
    Group {
        group: RuleSet,
    },
    Field {
        field: String,
        op: String,
        #[serde(default)]
        value: Value,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    /// List of names (keywords, people); text ops match any element.
    Keywords,
    Number,
    Date,
    Album,
    /// `(id, label)` pairs; rules store `id`.
    Choice(&'static [(&'static str, &'static str)]),
    Bool,
}

pub const AI_EDITS: &[(&str, &str)] = &[("denoise", "Denoise"), ("generativeFill", "Generative Fill"), ("none", "None")];
pub const MASK_TYPES: &[(&str, &str)] = &[
    ("subject", "Subject"),
    ("sky", "Sky"),
    ("background", "Background"),
    ("people", "People"),
    ("landscape", "Landscape"),
    ("object", "Object"),
    ("prompt", "Prompt"),
    ("concept", "Remembered Object"),
    ("brush", "Brush"),
    ("linear", "Linear Gradient"),
    ("radial", "Radial Gradient"),
    ("path", "Path"),
    ("colorRange", "Color Range"),
    ("luminanceRange", "Luminance Range"),
    ("depthRange", "Depth Range"),
    ("none", "None"),
];
pub const REMOVE_MODES: &[(&str, &str)] = &[
    ("remove", "Remove"),
    ("heal", "Heal"),
    ("clone", "Clone"),
    ("fill", "Content-Aware Fill"),
    ("flat", "Even Out"),
    ("generate", "Generative"),
    ("none", "None"),
];
pub fn ai_edits(p: &Photo) -> Vec<&'static str> {
    let mut out = Vec::new();
    if p.develop.enhance.denoise_enabled() {
        out.push("denoise");
    }
    if p.develop.spots.iter().any(|s| s.mode == lcc_develop::SpotMode::Generate && s.generated.is_some()) {
        out.push("generativeFill");
    }
    out
}
pub fn mask_types(p: &Photo) -> Vec<&'static str> {
    use lcc_develop::MaskShape as S;
    let mut out: Vec<&'static str> = Vec::new();
    for c in p.develop.masks.iter().flat_map(|m| m.components.iter()) {
        let t = match c.shape {
            S::Subject => "subject",
            S::Sky => "sky",
            S::Background => "background",
            S::People { .. } => "people",
            S::Landscape { .. } => "landscape",
            S::Object { .. } => "object",
            S::Prompt { .. } => "prompt",
            S::Concept { .. } => "concept",
            S::Brush { .. } => "brush",
            S::Linear { .. } => "linear",
            S::Radial { .. } => "radial",
            S::Path { .. } => "path",
            S::ColorRange { .. } => "colorRange",
            S::LuminanceRange { .. } => "luminanceRange",
            S::DepthRange { .. } => "depthRange",
        };
        if !out.contains(&t) {
            out.push(t);
        }
    }
    out
}
pub fn remove_modes(p: &Photo) -> Vec<&'static str> {
    use lcc_develop::SpotMode as M;
    let mut out: Vec<&'static str> = Vec::new();
    for s in &p.develop.spots {
        let m = match s.mode {
            M::Remove => "remove",
            M::Heal => "heal",
            M::Clone => "clone",
            M::Fill => "fill",
            M::Flat => "flat",
            M::Generate => "generate",
            M::Cable => "cable",
        };
        if !out.contains(&m) {
            out.push(m);
        }
    }
    out
}
pub const FIELDS: &[(&str, &str, Kind)] = &[
    ("rating", "Rating", Kind::Number),
    ("flag", "Pick Flag", Kind::Choice(&[("pick", "Picked"), ("reject", "Rejected"), ("none", "Unflagged")])),
    (
        "label",
        "Color Label",
        Kind::Choice(&[("red", "Red"), ("yellow", "Yellow"), ("green", "Green"), ("blue", "Blue"), ("purple", "Purple"), ("none", "No Label")]),
    ),
    ("text", "Any Searchable Text", Kind::Text),
    // Source
    ("album", "Collection", Kind::Album),
    ("virtualCopy", "Virtual Copy", Kind::Bool),
    ("copyName", "Copy Name", Kind::Text),
    ("stacked", "In a Stack", Kind::Bool),
    ("immich", "Immich", Kind::Choice(&[("linked", "Linked"), ("probable", "Probably Linked"), ("notLinked", "Not Linked")])),
    ("publishedVia", "Published Via", Kind::Text),
    ("publishCollection", "Publish Collection", Kind::Text),
    // File
    ("fileName", "Filename", Kind::Text),
    ("extension", "File Extension", Kind::Text),
    ("filePath", "File Path", Kind::Text),
    ("folder", "Folder", Kind::Text),
    ("kind", "File Type", Kind::Choice(&[("image", "Image"), ("raw", "Raw"), ("video", "Video")])),
    ("format", "File Format", Kind::Text),
    ("duration", "Video Duration", Kind::Number),
    ("fileSize", "File Size (MB)", Kind::Number),
    ("bitsPerChannel", "Bits Per Channel", Kind::Number),
    (
        "sourceColorMode",
        "Source Color Mode",
        Kind::Choice(&[
            ("rgb", "RGB"),
            ("gray", "Grayscale"),
            ("cmyk", "CMYK"),
            ("lab", "Lab"),
            ("raw", "Raw (colour filter array)"),
            ("other", "Other"),
        ]),
    ),
    ("sourceColorProfile", "Source Color Profile", Kind::Text),
    ("sameContent", "Same Content as Another Photo", Kind::Bool),
    ("missingFile", "Missing File", Kind::Bool),
    // Date
    ("captureDate", "Capture Date", Kind::Date),
    ("importDate", "Import Date", Kind::Date),
    ("editDate", "Edit Date", Kind::Date),
    ("lastExported", "Last Exported", Kind::Date),
    ("captureMonth", "Capture Month", Kind::Number),
    ("captureDay", "Capture Day", Kind::Number),
    // Keywords & People
    ("keywords", "Keywords", Kind::Keywords),
    ("keywordCount", "Keyword Count", Kind::Number),
    ("person", "People", Kind::Keywords),
    ("personCount", "People Count", Kind::Number),
    ("faceCount", "Face Count", Kind::Number),
    // Description
    ("title", "Title", Kind::Text),
    ("caption", "Caption", Kind::Text),
    ("altText", "Alt Text", Kind::Text),
    ("extendedDescription", "Extended Description", Kind::Text),
    ("labelText", "Label Text", Kind::Text),
    ("iptcText", "Any Searchable IPTC", Kind::Text),
    ("exifText", "Any Searchable EXIF", Kind::Text),
    ("creator", "Creator", Kind::Text),
    ("copyright", "Copyright", Kind::Text),
    ("usageTerms", "Rights Usage Terms", Kind::Text),
    (
        "copyrightStatus",
        "Copyright Status",
        Kind::Choice(&[("copyrighted", "Copyrighted"), ("publicDomain", "Public Domain"), ("unknown", "Unknown")]),
    ),
    // Camera Info
    ("camera", "Camera", Kind::Text),
    ("lens", "Lens", Kind::Text),
    ("focalLength", "Focal Length", Kind::Number),
    ("aperture", "Aperture", Kind::Number),
    ("shutterSpeed", "Shutter Speed", Kind::Number),
    ("iso", "ISO Speed", Kind::Number),
    ("flash", "Flash", Kind::Bool),
    ("exposureBias", "Exposure Bias", Kind::Number),
    ("cameraSerial", "Camera Serial Number", Kind::Text),
    // Location
    ("location", "Location", Kind::Text),
    ("sublocation", "Sublocation", Kind::Text),
    ("city", "City", Kind::Text),
    ("state", "State / Province", Kind::Text),
    ("country", "Country", Kind::Text),
    ("countryCode", "Country Code", Kind::Text),
    ("hasGps", "Has GPS", Kind::Bool),
    // Size
    ("longEdge", "Long Edge", Kind::Number),
    ("shortEdge", "Short Edge", Kind::Number),
    ("width", "Width (pixels)", Kind::Number),
    ("height", "Height (pixels)", Kind::Number),
    ("aspect", "Aspect Ratio", Kind::Choice(&[("landscape", "Landscape (wide)"), ("portrait", "Portrait (tall)"), ("square", "Square")])),
    ("megapixels", "Megapixels", Kind::Number),
    ("longEdgeUncropped", "Long Edge (uncropped)", Kind::Number),
    ("shortEdgeUncropped", "Short Edge (uncropped)", Kind::Number),
    ("widthUncropped", "Width (uncropped, pixels)", Kind::Number),
    ("heightUncropped", "Height (uncropped, pixels)", Kind::Number),
    ("megapixelsUncropped", "Megapixels (uncropped)", Kind::Number),
    // Develop
    ("edited", "Has Edits", Kind::Bool),
    ("hasAdjustments", "Has Adjustments", Kind::Bool),
    ("developPreset", "Develop Preset", Kind::Choice(&[("default", "Default"), ("specified", "Specified"), ("custom", "Custom")])),
    ("lensCorrections", "Lens Profile Corrections", Kind::Bool),
    ("removeCa", "Remove Chromatic Aberration", Kind::Bool),
    ("hasPointColor", "Has Point Color", Kind::Bool),
    ("hdrEdit", "HDR Edit Mode", Kind::Bool),
    ("hasAi", "Has AI", Kind::Bool),
    ("hasGenAi", "Has Generative AI", Kind::Bool),
    ("aiEdit", "AI Edit", Kind::Choice(AI_EDITS)),
    ("maskType", "Masking", Kind::Choice(MASK_TYPES)),
    ("manualRemove", "Manual Remove", Kind::Choice(REMOVE_MODES)),
    ("cropped", "Cropped", Kind::Bool),
    ("hasSnapshots", "Has Snapshots", Kind::Bool),
    ("smartPreview", "Has Smart Preview", Kind::Bool),
    ("treatment", "Treatment", Kind::Choice(&[("color", "In Color"), ("monochrome", "Black & White")])),
    ("processVersion", "Process Version", Kind::Number),
    ("vignettingReference", "Vignetting Reference", Kind::Choice(&[("reference", "Reference"), ("none", "Not a Reference")])),
    // Assisted Culling
    ("sharpness", "Focus (assisted culling)", Kind::Number),
    ("bestOfGroup", "Best of Similar Shots", Kind::Bool),
    ("clipped", "Clipped (assisted culling)", Kind::Number),
    ("eyesOpen", "Eyes Open", Kind::Number),
    ("aesthetic", "Aesthetic", Kind::Number),
    ("cullScore", "Cull Score", Kind::Number),
    ("suggestedStars", "Suggested Stars (assisted culling)", Kind::Number),
    ("cullBadge", "Cull Badge", Kind::Choice(&[("select", "Select"), ("review", "Review"), ("reject", "Reject"), ("cleared", "Cleared")])),
    ("subjectFocus", "Subject Focus", Kind::Number),
    ("eyeFocus", "Eye Focus", Kind::Number),
    ("eyesState", "Eyes State", Kind::Choice(&[("open", "Open"), ("closed", "Closed"), ("uncertain", "Can't Tell"), ("none", "No Faces")])),
    ("misfireScore", "Misfire Score", Kind::Number),
    ("underexposedScore", "Underexposed Score", Kind::Number),
    ("overexposedScore", "Overexposed Score", Kind::Number),
    ("documentScore", "Document Score", Kind::Number),
    // Image Quality Scanner (issue #1313)
    ("qualityScore", "Quality Score", Kind::Number),
    ("qualitySharpness", "Sharpness (quality scan)", Kind::Number),
    ("qualityNoise", "Noise (quality scan)", Kind::Number),
    ("qualityExposure", "Exposure (quality scan)", Kind::Number),
    ("qualityCompression", "Compression (quality scan)", Kind::Number),
    ("qualityVerdict", "Quality Verdict", Kind::Choice(&[("accepted", "Accepted"), ("pending", "Pending"), ("rejected", "Rejected")])),
    // AI aesthetic score (issue #488)
    ("aiAesthetic", "AI Aesthetic Score", Kind::Number),
];

pub const TOP_LEVEL_FIELDS: &[&str] = &["rating", "flag", "label", "text"];

pub const FIELD_GROUPS: &[(&str, &[&str])] = &[
    ("Source", &["album", "virtualCopy", "copyName", "stacked", "immich", "publishedVia", "publishCollection"]),
    (
        "File",
        &[
            "fileName",
            "extension",
            "filePath",
            "folder",
            "kind",
            "format",
            "duration",
            "fileSize",
            "bitsPerChannel",
            "sourceColorMode",
            "sourceColorProfile",
            "sameContent",
            "missingFile",
        ],
    ),
    ("Date", &["captureDate", "importDate", "editDate", "lastExported", "captureMonth", "captureDay"]),
    ("Keywords & People", &["keywords", "keywordCount", "person", "personCount", "faceCount"]),
    (
        "Description",
        &[
            "title",
            "caption",
            "altText",
            "extendedDescription",
            "labelText",
            "iptcText",
            "exifText",
            "creator",
            "copyright",
            "usageTerms",
            "copyrightStatus",
        ],
    ),
    ("Camera Info", &["camera", "lens", "focalLength", "aperture", "shutterSpeed", "iso", "flash", "exposureBias", "cameraSerial"]),
    ("Location", &["location", "sublocation", "city", "state", "country", "countryCode", "hasGps"]),
    (
        "Size",
        &[
            "longEdge",
            "shortEdge",
            "width",
            "height",
            "aspect",
            "megapixels",
            "longEdgeUncropped",
            "shortEdgeUncropped",
            "widthUncropped",
            "heightUncropped",
            "megapixelsUncropped",
        ],
    ),
    (
        "Develop",
        &[
            "edited",
            "hasAdjustments",
            "developPreset",
            "lensCorrections",
            "removeCa",
            "hasPointColor",
            "hdrEdit",
            "hasAi",
            "hasGenAi",
            "aiEdit",
            "maskType",
            "manualRemove",
            "cropped",
            "hasSnapshots",
            "smartPreview",
            "treatment",
            "processVersion",
            "vignettingReference",
        ],
    ),
    (
        "Assisted Culling",
        &[
            "sharpness",
            "bestOfGroup",
            "clipped",
            "eyesOpen",
            "aesthetic",
            "cullScore",
            "suggestedStars",
            "cullBadge",
            "subjectFocus",
            "eyeFocus",
            "eyesState",
            "misfireScore",
            "underexposedScore",
            "overexposedScore",
            "documentScore",
        ],
    ),
    // the AI aesthetic score sits with the other quality scores: a group of its own outgrew the field menu (#488)
    (
        "Image Quality",
        &["qualityScore", "qualitySharpness", "qualityNoise", "qualityExposure", "qualityCompression", "qualityVerdict", "aiAesthetic"],
    ),
];

pub fn field_group(field: &str) -> Option<&'static str> {
    FIELD_GROUPS.iter().find(|g| g.1.contains(&field)).map(|g| g.0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// 0-based indices into nested `RuleSet`s (`[]` for top-level filter issues).
    pub path: Vec<usize>,
    pub field: Option<String>,
    pub issue: Issue,
    pub message: String,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let at: Vec<String> = self.path.iter().map(|i| (i.saturating_add(1)).to_string()).collect();
        if at.is_empty() { write!(f, "{}", self.message) } else { write!(f, "rule {}: {}", at.join("."), self.message) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Issue {
    UnknownField,
    NoSuchOperator,
    NotYesNo,
    NeedsNumber,
    NeedsShutterSpeed,
    NeedsDate,
    DatesReversed,
    NeedsTwoValues,
    NeedsCount,
    UnknownUnit,
    NotAChoice,
    NeedsTextOrEmpty,
    NeedsTextOrNotEmpty,
    NeedsNamesOrEmpty,
    NeedsNamesOrNotEmpty,
    NeedsText,
    NoRatingMatches,
    ChooseAlbum,
    NoSuchAlbum,
    AlbumLoop,
    FolderAlbum,
    EmptyGroup,
    /// The collection this rule tests (or its collection filter) is a smart collection whose own rules need fixing.
    /// Reported on the collection that tests it ([`Catalog::smart_album_problems`]), not by [`RuleSet::check`]: the
    /// fix is in the other collection, so it must not keep this one from being saved.
    UnreadableAlbum,
    /// The Memories (On This Day) settings of a smart collection can't be read ([`Filter::memories_problem`]).
    BadMemoriesDay,
}

impl Issue {
    pub const ALL: [Issue; 24] = [
        Issue::UnknownField,
        Issue::NoSuchOperator,
        Issue::NotYesNo,
        Issue::NeedsNumber,
        Issue::NeedsShutterSpeed,
        Issue::NeedsDate,
        Issue::DatesReversed,
        Issue::NeedsTwoValues,
        Issue::NeedsCount,
        Issue::UnknownUnit,
        Issue::NotAChoice,
        Issue::NeedsTextOrEmpty,
        Issue::NeedsTextOrNotEmpty,
        Issue::NeedsNamesOrEmpty,
        Issue::NeedsNamesOrNotEmpty,
        Issue::NeedsText,
        Issue::NoRatingMatches,
        Issue::ChooseAlbum,
        Issue::NoSuchAlbum,
        Issue::AlbumLoop,
        Issue::FolderAlbum,
        Issue::EmptyGroup,
        Issue::UnreadableAlbum,
        Issue::BadMemoriesDay,
    ];

    pub fn text(self) -> &'static str {
        match self {
            Issue::UnknownField => "isn't a field rules know",
            Issue::NoSuchOperator => "can't be tested that way",
            Issue::NotYesNo => "is yes or no",
            Issue::NeedsNumber => "needs a number",
            Issue::NeedsShutterSpeed => "needs a time like 1/250 or 2",
            Issue::NeedsDate => "needs a date like 2026, 2026-08 or 2026-08-14",
            Issue::DatesReversed => "has the first date after the second",
            Issue::NeedsTwoValues => "needs two values",
            Issue::NeedsCount => "needs a number more than 0",
            Issue::UnknownUnit => "needs hours, days, weeks, months or years",
            Issue::NotAChoice => "isn't one of the choices",
            Issue::NeedsTextOrEmpty => "needs something to look for (or use “is empty”)",
            Issue::NeedsTextOrNotEmpty => "needs something to look for (or use “isn't empty”)",
            Issue::NeedsNamesOrEmpty => "needs something to look for (or use “are empty”)",
            Issue::NeedsNamesOrNotEmpty => "needs something to look for (or use “aren't empty”)",
            Issue::NeedsText => "needs text",
            Issue::NoRatingMatches => "can't match any rating from 0 to 5",
            Issue::ChooseAlbum => "needs a collection",
            Issue::NoSuchAlbum => "names a collection that no longer exists",
            Issue::AlbumLoop => "would make this collection include itself through other smart collections",
            Issue::FolderAlbum => "can't test a folder; choose a collection in it",
            Issue::EmptyGroup => "This group is empty: add a rule or remove it.",
            Issue::UnreadableAlbum => "tests a collection whose rules need fixing",
            Issue::BadMemoriesDay => "The On This Day settings can't be read, so this collection lists no photos.",
        }
    }
}

type Found = Option<(Issue, String)>;

fn field_problem(field: &str, op: &str, value: &Value, cat: &Catalog, owner: Option<crate::AlbumId>) -> Found {
    let Some(kind) = field_kind(field) else { return Some((Issue::UnknownField, format!("unknown field `{field}`"))) };
    if !ops_for(kind).iter().any(|o| o.0 == op) {
        return Some((Issue::NoSuchOperator, format!("`{field}` has no operator `{op}`")));
    }
    if !takes_value(op) {
        return None;
    }
    match kind {
        Kind::Bool => bool_value(value).is_none().then(|| (Issue::NotYesNo, format!("`{field}` is yes or no, not {value}"))),
        Kind::Album => album_problem(value, cat, owner),
        Kind::Number => {
            let each = match value {
                Value::Array(a) if op == "between" && a.len() == 2 => a.iter().find_map(|v| number_problem(field, v)),
                _ if op == "between" => Some((Issue::NeedsTwoValues, format!("`{field}` between needs two values, not {value}"))),
                v => number_problem(field, v),
            };
            // a rating rule no rating could meet ("is 9", "≥ 7"); "< 6" is fine, if broad
            each.or_else(|| {
                let label = ops_for(kind).iter().find(|o| o.0 == op).map_or(op, |o| o.1);
                (field == "rating" && !(0..=5).any(|r| num_op(op, Some(f64::from(r)), value)))
                    .then(|| (Issue::NoRatingMatches, format!("no rating 0–5 {label} {value}")))
            })
        }
        Kind::Date => date_problem(field, op, value),
        Kind::Choice(choices) => choice_problem(field, value, choices, cat),
        Kind::Text | Kind::Keywords => match value {
            Value::String(s) if !s.trim().is_empty() => None,
            Value::String(_) | Value::Null => {
                // the hint names the operator as the menu does: Keywords and People say "are empty"
                let not = matches!(op, "isNot" | "notContains");
                let (issue, instead) = match (kind, not) {
                    (Kind::Keywords, false) => (Issue::NeedsNamesOrEmpty, "are empty"),
                    (Kind::Keywords, true) => (Issue::NeedsNamesOrNotEmpty, "aren't empty"),
                    (_, false) => (Issue::NeedsTextOrEmpty, "is empty"),
                    (_, true) => (Issue::NeedsTextOrNotEmpty, "isn't empty"),
                };
                Some((issue, format!("`{field}` needs something to look for (or use “{instead}”)")))
            }
            Value::Number(_) => None,
            other => Some((Issue::NeedsText, format!("`{field}` needs text, not {other}"))),
        },
    }
}

fn number_problem(field: &str, v: &Value) -> Found {
    if field == "shutterSpeed" {
        return shutter_value(v).is_null().then(|| (Issue::NeedsShutterSpeed, format!("`shutterSpeed` needs a time like 1/250 or 2, not {v}")));
    }
    number(v).filter(|n| n.is_finite()).is_none().then(|| (Issue::NeedsNumber, format!("`{field}` needs a number, not {v}")))
}

/// The album an Album rule names: its id as a whole number, written as a number (`3`, `3.0`) or a
/// numeric string (`"3"`). The check, the matcher and the editor all read it this way.
pub fn album_rule_id(value: &Value) -> Option<crate::AlbumId> {
    number(value).filter(|n| n.is_finite() && *n >= 0.0 && n.fract() == 0.0).map(|n| crate::AlbumId(n as u64))
}

/// An Album rule's value: an album that exists and holds photos (a plain or a smart album, not a
/// folder of albums), and, for the rules of `owner`, not one that leads back to it (a smart album
/// testing itself, directly or through others).
fn album_problem(v: &Value, cat: &Catalog, owner: Option<crate::AlbumId>) -> Found {
    if v.is_null() {
        return Some((Issue::ChooseAlbum, "choose a collection".into()));
    }
    match album_rule_id(v).and_then(|id| cat.album(id)) {
        None => Some((Issue::NoSuchAlbum, format!("no collection {v}"))),
        Some(a) if owner.is_some_and(|o| a.id == o || cat.album_reaches(a.id, o)) => {
            Some((Issue::AlbumLoop, format!("collection {v} would make this collection include itself")))
        }
        Some(a) if a.folder => Some((Issue::FolderAlbum, format!("collection {v} is a folder; choose a collection in it"))),
        Some(_) => None,
    }
}

/// A rule date in its one reading: `2026`, `2026-08`, `2026-08-14`, then optionally `T10`,
/// `T10:00` or `T10:00:00` (a space works as the `T`), and after whole seconds a fraction and a
/// time zone as imported capture times carry them (`.250`, `+02:00`, `Z`); a real date and time
/// (no month 13, no 30 February, no 25 o'clock). Anything else is [`Issue::NeedsDate`]. The check
/// and the matcher both read dates this way.
pub fn rule_date(s: &str) -> Result<String, Issue> {
    const PATTERN: &str = "dddd-dd-ddTdd:dd:dd";
    let s: String = s.trim().char_indices().map(|(i, c)| if i == 10 && c == ' ' { 'T' } else { c }).collect();
    let shaped = |t: &str| {
        matches!(t.len(), 4 | 7 | 10 | 13 | 16 | 19)
            && t.chars().zip(PATTERN.chars()).all(|(c, p)| if p == 'd' { c.is_ascii_digit() } else { c == p })
    };
    // after whole seconds, a fraction and a zone as imports write them (.250, +02:00 or Z)
    let tail_ok = |rest: &str| {
        let after_fraction = match rest.strip_prefix('.') {
            Some(f) => {
                let digits = f.bytes().take_while(u8::is_ascii_digit).count();
                if !(1..=9).contains(&digits) {
                    return false;
                }
                f.get(digits..).unwrap_or("")
            }
            None => rest,
        };
        let zone = after_fraction.as_bytes();
        match zone {
            [] | [b'Z' | b'z'] => true,
            [b'+' | b'-', h1, h2, b':', m1, m2] => {
                if ![h1, h2, m1, m2].iter().all(|c| c.is_ascii_digit()) {
                    return false;
                }
                let hours = (*h1 - b'0') * 10 + (*h2 - b'0');
                let minutes = (*m1 - b'0') * 10 + (*m2 - b'0');
                // a real UTC offset: at most +-18:00, minutes below 60
                minutes < 60 && (hours < 18 || hours == 18 && minutes == 0)
            }
            _ => false,
        }
    };
    let with_zone = s.get(..19).is_some_and(shaped) && s.get(19..).is_some_and(tail_ok);
    if !shaped(&s) && !with_zone {
        return Err(Issue::NeedsDate);
    }
    let part = |a: usize, b: usize| s.get(a..b).and_then(|t| t.parse::<u32>().ok());
    let time_ok = part(11, 13).is_none_or(|h| h < 24) && part(14, 16).is_none_or(|m| m < 60) && part(17, 19).is_none_or(|x| x < 60);
    let day = match s.len().min(19) {
        4 => format!("{s}-01-01"),
        7 => format!("{s}-01"),
        _ => s.get(..10).unwrap_or("").to_string(),
    };
    if time_ok && crate::dates::normalize_iso(&day).is_some() { Ok(s) } else { Err(Issue::NeedsDate) }
}

fn date_problem(field: &str, op: &str, value: &Value) -> Found {
    let date = |v: &Value| match v.as_str().map(rule_date) {
        Some(Ok(_)) => None,
        _ => Some((Issue::NeedsDate, format!("`{field}` needs a date like 2026, 2026-08 or 2026-08-14, not {v}"))),
    };
    match op {
        "inLast" | "notInLast" => {
            let (n, unit) = match value {
                Value::Object(o) => (o.get("n").and_then(number), o.get("unit").cloned().unwrap_or(Value::Null)),
                v => (number(v), Value::Null),
            };
            if !n.is_some_and(|n| n.is_finite() && n > 0.0) {
                return Some((Issue::NeedsCount, format!("`{field}` needs a number of hours, days, weeks, months or years more than 0")));
            }
            unit_secs(&unit).is_none().then(|| (Issue::UnknownUnit, format!("`{field}`: unknown unit {unit} (hours, days, weeks, months or years)")))
        }
        "between" => match value {
            Value::Array(a) if a.len() == 2 => a.iter().find_map(date).or_else(|| {
                let bound = |i: usize| a.get(i).and_then(Value::as_str).and_then(|d| rule_date(d).ok()).unwrap_or_default();
                let (from, to) = (bound(0), bound(1));
                (from > to && !from.starts_with(&to)).then(|| (Issue::DatesReversed, format!("`{field}`: the first date is after the second")))
            }),
            _ => Some((Issue::NeedsTwoValues, format!("`{field}` between needs two dates, not {value}"))),
        },
        _ => date(value),
    }
}

fn choice_problem(field: &str, value: &Value, choices: &[(&str, &str)], cat: &Catalog) -> Found {
    let known = value.as_str().is_some_and(|s| {
        choices.iter().any(|c| c.0.eq_ignore_ascii_case(s.trim()))
            || match field {
                "flag" => matches!(s.trim().to_lowercase().as_str(), "picked" | "rejected"),
                // a colour's name or the custom name given to it
                "label" => cat.label_from_name(s).is_some(),
                "copyrightStatus" => crate::CopyrightStatus::parse(s).is_some(),
                _ => false,
            }
    });
    let ids: Vec<&str> = choices.iter().map(|c| c.0).collect();
    (!known).then(|| (Issue::NotAChoice, format!("`{field}` is one of {}, not {value}", ids.join(", "))))
}

thread_local! {
    /// The smart albums whose rules are being evaluated on this thread, outermost first.
    static EVALUATING: std::cell::RefCell<Vec<crate::AlbumId>> = const { std::cell::RefCell::new(Vec::new()) };
}

thread_local! {
    /// While one outermost question is answered (is this photo in album X?): what each smart album
    /// it leads to answered for each photo, so an album tested many times along the way (X tests Y
    /// twice, Y tests Z twice…) is worked out once, not 2^depth times. Cleared when it ends.
    static ANSWERS: std::cell::RefCell<std::collections::HashMap<(crate::AlbumId, crate::PhotoId), bool>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

thread_local! {
    /// While [`AlbumPass`] is alive on this thread: the photos of each smart album that was counted whole, with
    /// the longest chain of smart albums (itself included) its rules lead through.
    static PASS: std::cell::RefCell<Option<std::collections::HashMap<crate::AlbumId, (usize, crate::tally::Members)>>> =
        const { std::cell::RefCell::new(None) };
}

/// One pass over one catalog state that counts every smart album whole. Each album put in with `remember`
/// answers [`smart_album_holds`] from its photos, not from its rules, until the pass is dropped (it can't outlive
/// the state it was made of: it exists only inside the counting function).
///
/// Only an album whose rules lead to no loop may be remembered, and only with the height of its chain: its answer
/// then doesn't depend on which albums are being evaluated around it, as long as the chain still fits under
/// [`MAX_ALBUM_DEPTH`] from where it is asked (checked on every use; otherwise the rules are evaluated as before).
pub(crate) struct AlbumPass {
    outer: Option<std::collections::HashMap<crate::AlbumId, (usize, crate::tally::Members)>>,
}

impl AlbumPass {
    pub(crate) fn begin() -> AlbumPass {
        AlbumPass { outer: PASS.with_borrow_mut(|p| p.replace(std::collections::HashMap::new())) }
    }

    /// `id` holds exactly `members`, and its rules lead through a chain of `height` smart albums (itself included),
    /// none of them in a loop.
    pub(crate) fn remember(&self, id: crate::AlbumId, height: usize, members: crate::tally::Members) {
        PASS.with_borrow_mut(|p| {
            if let Some(p) = p {
                p.insert(id, (height, members));
            }
        });
    }

    /// Ends the pass, giving back what was remembered.
    pub(crate) fn finish(self) -> std::collections::HashMap<crate::AlbumId, crate::tally::Members> {
        PASS.with_borrow_mut(Option::take).unwrap_or_default().into_iter().map(|(id, (_, members))| (id, members)).collect()
    }
}

impl Drop for AlbumPass {
    fn drop(&mut self) {
        let outer = self.outer.take();
        PASS.with_borrow_mut(|p| *p = outer);
    }
}

/// What a counting pass knows of smart album `id` for `photo`, when asking now can't give another answer than
/// evaluating its rules would: the chain below it fits under [`MAX_ALBUM_DEPTH`] from the albums being evaluated.
fn pass_answer(id: crate::AlbumId, photo: crate::PhotoId) -> Option<bool> {
    PASS.with_borrow(|p| {
        let (height, members) = p.as_ref()?.get(&id)?;
        let depth = EVALUATING.with_borrow(Vec::len);
        (depth + height <= MAX_ALBUM_DEPTH).then(|| members.holds(photo))
    })
}

#[cfg(test)]
thread_local! {
    /// How many times a smart album's rules were worked out on this thread (tests count them).
    pub(crate) static EVALUATED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether `photo` is in smart album `id`, by `matches` (its rules), remembered for the rest of the
/// outermost question and guarded by [`evaluating`] (a loop or a chain too deep holds nothing).
pub(crate) fn smart_album_holds(id: crate::AlbumId, photo: crate::PhotoId, matches: impl FnOnce() -> bool) -> bool {
    if let Some(known) = pass_answer(id, photo) {
        return known;
    }
    if let Some(known) = ANSWERS.with_borrow(|a| a.get(&(id, photo)).copied()) {
        return known;
    }
    #[cfg(test)]
    EVALUATED.with(|n| n.set(n.get() + 1));
    // the outermost question forgets the answers when it ends, however it ends
    struct Forget(bool);
    impl Drop for Forget {
        fn drop(&mut self) {
            if self.0 {
                ANSWERS.with_borrow_mut(std::collections::HashMap::clear);
            }
        }
    }
    let _forget = Forget(EVALUATING.with_borrow(Vec::is_empty));
    let answer = evaluating(id, matches);
    if let Some(a) = answer {
        ANSWERS.with_borrow_mut(|known| known.insert((id, photo), a));
    }
    answer.unwrap_or(false)
}

/// How deep smart albums may test smart albums before the innermost counts as holding nothing.
pub(crate) const MAX_ALBUM_DEPTH: usize = 32;

/// How deep rule groups may nest in a smart album's rules ([`RuleSet::nesting`]): far past anything a person builds, and
/// well inside what the walks over the rules (recursion on the nesting) carry on a small stack.
pub const MAX_RULE_NESTING: usize = 64;

/// Run `f` as the evaluation of smart album `id`'s rules: `None` (so it holds nothing) when `id`
/// is already being evaluated (a loop the check would refuse, saved anyway) or the chain is
/// deeper than [`MAX_ALBUM_DEPTH`]. Loops cost one pass round them, never a stack overflow.
pub(crate) fn evaluating<T>(id: crate::AlbumId, f: impl FnOnce() -> T) -> Option<T> {
    let entered = EVALUATING.with_borrow_mut(|stack| {
        let ok = !stack.contains(&id) && stack.len() < MAX_ALBUM_DEPTH;
        if ok {
            stack.push(id);
        }
        ok
    });
    if !entered {
        return None;
    }
    // leaves the stack as it was, however `f` ends
    struct Leave;
    impl Drop for Leave {
        fn drop(&mut self) {
            EVALUATING.with_borrow_mut(|stack| {
                stack.pop();
            });
        }
    }
    let _leave = Leave;
    Some(f())
}

/// How a summary names an Album rule's album: “Name”, or `#9` when there is no such album.
pub fn album_name(value: &Value, cat: Option<&Catalog>) -> String {
    let id = album_rule_id(value);
    match id.and_then(|id| cat.and_then(|c| c.album(id))) {
        Some(a) => format!("“{}”", a.name),
        None => id.map_or_else(|| value.to_string(), |id| format!("#{}", id.0)),
    }
}

/// What a yes/no rule's value means: `true`, `"yes"`, `1` (or `1.0`) or no value is yes; `false`,
/// `"no"`, `0` is no (strings in any case); `None` for anything else, which matches nothing.
pub fn bool_value(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::Null => Some(true),
        Value::Number(n) => match n.as_f64() {
            Some(1.0) => Some(true),
            Some(0.0) => Some(false),
            _ => None,
        },
        Value::String(s) => match s.trim().to_lowercase().as_str() {
            "true" | "yes" | "1" => Some(true),
            "false" | "no" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// The display label of a yes/no value.
pub fn bool_label(b: bool) -> &'static str {
    if b { "Yes" } else { "No" }
}

/// The display label of choice `id` of `field` ("Public Domain" for `publicDomain`); `None` when
/// `field` isn't a choice field or has no such choice.
pub fn choice_label(field: &str, id: &str) -> Option<&'static str> {
    let Some(Kind::Choice(choices)) = field_kind(field) else { return None };
    choices.iter().find(|c| c.0 == id).map(|c| c.1)
}

/// The display label of `field`; `None` for an unknown field.
pub fn field_label(field: &str) -> Option<&'static str> {
    FIELDS.iter().find(|f| f.0 == field).map(|f| f.1)
}

/// The operators for a field kind: (id, label).
pub fn ops_for(kind: Kind) -> &'static [(&'static str, &'static str)] {
    match kind {
        Kind::Text => &[
            ("contains", "contains"),
            ("notContains", "doesn't contain"),
            ("is", "is"),
            ("isNot", "isn't"),
            ("startsWith", "starts with"),
            ("endsWith", "ends with"),
            ("isEmpty", "is empty"),
            ("isNotEmpty", "isn't empty"),
        ],
        Kind::Keywords => &[
            ("contains", "contains"),
            ("notContains", "doesn't contain"),
            ("is", "is"),
            ("startsWith", "starts with"),
            ("isEmpty", "are empty"),
            ("isNotEmpty", "aren't empty"),
        ],
        Kind::Number => {
            &[("is", "is"), ("isNot", "isn't"), ("gte", "is ≥"), ("lte", "is ≤"), ("gt", "is >"), ("lt", "is <"), ("between", "is between")]
        }
        Kind::Date => &[
            ("is", "is"),
            ("after", "is after"),
            ("before", "is before"),
            ("between", "is between"),
            ("inLast", "is in the last"),
            ("notInLast", "isn't in the last"),
            ("today", "is today"),
            ("yesterday", "is yesterday"),
            ("thisWeek", "is in this week"),
            ("thisMonth", "is in this month"),
            ("thisYear", "is in this year"),
            ("isEmpty", "is unknown"),
        ],
        Kind::Choice(_) | Kind::Album => &[("is", "is"), ("isNot", "isn't")],
        Kind::Bool => &[("is", "is")],
    }
}

pub fn field_kind(field: &str) -> Option<Kind> {
    if let Some(key) = plugin_field(field) {
        return Some(if is_numeric_plugin_field(key) { Kind::Number } else { Kind::Text });
    }
    FIELDS.iter().find(|f| f.0 == field).map(|f| f.2)
}

/// The rule field id of plug-in metadata field `key` of plug-in `plugin` (see [`crate::Photo::plugin_fields`]).
pub fn plugin_field_id(plugin: &str, key: &str) -> String {
    format!("plugin:{plugin}/{key}")
}

/// `"plugin:<plug-in id>/<key>"` → the [`crate::Photo::plugin_fields`] key `"<plug-in id>/<key>"`.
pub fn plugin_field(field: &str) -> Option<&str> {
    field.strip_prefix("plugin:").filter(|k| k.split_once('/').is_some_and(|(p, f)| !p.is_empty() && !f.is_empty()))
}

/// The plug-in metadata fields that hold numbers (`"<plug-in id>/<key>"`): rules compare them as
/// numbers (is ≥, is between, …). The catalog doesn't know plug-ins: the engine says which, from
/// the installed plug-ins' manifests ([`set_numeric_plugin_fields`]); others are text.
pub fn set_numeric_plugin_fields(keys: impl IntoIterator<Item = String>) {
    numeric_fields::replace(keys.into_iter().collect());
}

fn is_numeric_plugin_field(key: &str) -> bool {
    numeric_fields::contains(key)
}

/// Counts the changes [`set_numeric_plugin_fields`] made: rules read for a pass, and counts made of them, are kept only
/// for one count (how a rule on a plug-in field is read changes with no op).
pub(crate) fn numeric_fields_generation() -> u64 {
    numeric_fields::generation()
}

/// The plug-in number fields: one setting for the process (the engine says which fields hold numbers).
#[cfg(not(test))]
mod numeric_fields {
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{PoisonError, RwLock};

    static FIELDS: RwLock<BTreeSet<String>> = RwLock::new(BTreeSet::new());
    static GENERATION: AtomicU64 = AtomicU64::new(0);

    pub(super) fn replace(keys: BTreeSet<String>) {
        let mut g = FIELDS.write().unwrap_or_else(PoisonError::into_inner);
        if *g != keys {
            *g = keys;
            GENERATION.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn contains(key: &str) -> bool {
        FIELDS.read().unwrap_or_else(PoisonError::into_inner).contains(key)
    }

    pub(super) fn generation() -> u64 {
        GENERATION.load(Ordering::Relaxed)
    }
}

/// In the tests the setting is the test thread's own, so tests that change it can't change it under tests that run beside
/// them (and a tally of another test is not told its plug-in fields changed).
#[cfg(test)]
mod numeric_fields {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeSet;

    thread_local! {
        static FIELDS: RefCell<BTreeSet<String>> = const { RefCell::new(BTreeSet::new()) };
        static GENERATION: Cell<u64> = const { Cell::new(0) };
    }

    pub(super) fn replace(keys: BTreeSet<String>) {
        FIELDS.with_borrow_mut(|g| {
            if *g != keys {
                *g = keys;
                GENERATION.set(GENERATION.get() + 1);
            }
        });
    }

    pub(super) fn contains(key: &str) -> bool {
        FIELDS.with_borrow(|g| g.contains(key))
    }

    pub(super) fn generation() -> u64 {
        GENERATION.get()
    }
}

/// A plug-in field's value as rules and searches see it: text, `true` / `false`, a number as written.
pub fn plugin_value_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Date operators that name a calendar span around [`now`] (weeks start on Monday) and take no value.
pub const CALENDAR_OPS: [&str; 5] = ["today", "yesterday", "thisWeek", "thisMonth", "thisYear"];

/// Whether a rule with operator `op` needs a value (`isEmpty` and the calendar spans don't).
pub fn takes_value(op: &str) -> bool {
    !matches!(op, "isEmpty" | "isNotEmpty") && !CALENDAR_OPS.contains(&op)
}

/// Whether the date part of `have` (an ISO time) falls in the calendar span `op` names around `now`.
fn calendar_op(op: &str, have: &str, now: &str) -> bool {
    let (Some(day), Some(today)) = (have.get(..10), now.get(..10)) else { return false };
    let back = |days: i64| crate::dates::shift_iso(today, -days * 86_400).and_then(|d| d.get(..10).map(str::to_string));
    match op {
        "today" => day == today,
        "yesterday" => back(1).is_some_and(|y| day == y),
        "thisWeek" => {
            let since_monday = crate::dates::weekday(today).and_then(|w| crate::dates::WEEKDAYS.iter().position(|d| *d == w)).unwrap_or(0);
            back(since_monday as i64).is_some_and(|monday| day >= monday.as_str() && day <= today)
        }
        "thisMonth" => today.get(..7).is_some_and(|m| day.starts_with(m)),
        "thisYear" => today.get(..4).is_some_and(|y| day.starts_with(y)),
        _ => false,
    }
}

thread_local! {
    static NOW: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Set the time "in the last…" rules count back from (the engine's clock; tests).
pub fn set_now(iso: Option<String>) {
    NOW.with(|n| *n.borrow_mut() = iso);
}

/// The current time as ISO 8601: [`set_now`]'s, else this computer's local time.
pub fn now() -> String {
    if let Some(n) = NOW.with(|n| n.borrow().clone()) {
        return n;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::dates::now_local()
    }
    #[cfg(target_arch = "wasm32")]
    {
        "2026-01-01T00:00:00".to_string()
    }
}

/// A flag as rules name it (its variant, lower case), without building a string per photo.
fn flag_name(f: crate::Flag) -> &'static str {
    match f {
        crate::Flag::None => "none",
        crate::Flag::Pick => "pick",
        crate::Flag::Reject => "reject",
    }
}

/// A colour label's colour as rules name it (lower case).
fn label_colour(l: crate::ColorLabel) -> &'static str {
    match l {
        crate::ColorLabel::Red => "red",
        crate::ColorLabel::Yellow => "yellow",
        crate::ColorLabel::Green => "green",
        crate::ColorLabel::Blue => "blue",
        crate::ColorLabel::Purple => "purple",
    }
}

/// A media kind as rules name it (lower case).
fn kind_name(k: crate::MediaKind) -> &'static str {
    match k {
        crate::MediaKind::Image => "image",
        crate::MediaKind::Raw => "raw",
        crate::MediaKind::Video => "video",
    }
}

fn lower(v: &Value) -> String {
    match v {
        Value::String(s) => folded(s.trim()),
        Value::Null => String::new(),
        other => folded(&other.to_string()),
    }
}

/// `s` lower-cased and in Unicode's composed form (NFC), as every text rule compares it: an accented letter can be
/// stored as one character or as a letter and a combining accent (macOS file names are decomposed, typed text is
/// composed), and both must match. Text that is composed already (all ASCII text is) is only lower-cased.
pub(crate) fn folded(s: &str) -> String {
    use unicode_normalization::{IsNormalized, UnicodeNormalization, is_nfc_quick};
    let lower = s.to_lowercase();
    match is_nfc_quick(lower.chars()) {
        IsNormalized::Yes => lower,
        _ => lower.nfc().collect(),
    }
}

/// The text a Text rule looks through: every searched field of `p`, trimmed and lower-cased.
pub(crate) fn rule_text_of(p: &Photo) -> String {
    let m = &p.meta;
    let text = [
        p.file_name.as_str(),
        &m.title,
        &m.caption,
        &m.camera,
        &m.lens,
        &m.location,
        &m.city,
        &m.state,
        &m.country,
        &m.alt_text,
        &m.headline,
        &m.category,
        &m.supplemental_categories.join(" "),
        &m.subject_code.join(" "),
        &p.format,
        &m.keywords.join(" "),
        &p.people().join(" "),
        p.copy_name.as_deref().unwrap_or(""),
        &p.plugin_fields.values().map(plugin_value_text).collect::<Vec<_>>().join(" "),
    ]
    .join(" ");
    folded(text.trim())
}

/// The IPTC fields of `p` joined, for Any Searchable IPTC.
fn iptc_text_of(p: &Photo) -> String {
    let m = &p.meta;
    [
        m.title.as_str(),
        &m.caption,
        &m.headline,
        &m.extended_description,
        &m.alt_text,
        &m.creator,
        &m.copyright,
        &m.usage_terms,
        &m.location,
        &m.city,
        &m.state,
        &m.country,
        &m.country_code,
        &m.category,
        &m.supplemental_categories.join(" "),
        &m.subject_code.join(" "),
        &m.keywords.join(" "),
    ]
    .join(" ")
}

/// The EXIF fields of `p` joined, for Any Searchable EXIF.
fn exif_text_of(p: &Photo) -> String {
    let m = &p.meta;
    [m.camera.as_str(), &m.lens, m.serial()].join(" ")
}

fn text_op(op: &str, have: &str, want: &str) -> bool {
    text_op_lowered(op, &folded(have.trim()), want)
}

/// [`text_op`] on text trimmed and lower-cased already.
fn text_op_lowered(op: &str, have: &str, want: &str) -> bool {
    match op {
        "contains" => want.split_whitespace().all(|w| have.contains(w)),
        "notContains" => !want.split_whitespace().any(|w| have.contains(w)),
        "is" => have == want,
        "isNot" => have != want,
        "startsWith" => have.starts_with(want),
        "endsWith" => have.ends_with(want),
        "isEmpty" => have.is_empty(),
        "isNotEmpty" => !have.is_empty(),
        _ => false,
    }
}

/// A [`Kind::Keywords`] op over a list of names: any name matches (none for `notContains`); `is`
/// also matches one level of a hierarchical keyword (`italy` in `travel|italy|rome`).
fn names_op<S: AsRef<str>>(op: &str, names: &[S], want: &str) -> bool {
    let names = names.iter().map(AsRef::as_ref);
    match op {
        "isEmpty" => names.clone().all(|n| n.trim().is_empty()),
        "isNotEmpty" => names.clone().any(|n| !n.trim().is_empty()),
        "notContains" => !names.clone().any(|n| text_op("contains", n, want)),
        _ => names.clone().any(|n| text_op(op, n, want) || (op == "is" && folded(n).split('|').any(|part| part.trim() == want))),
    }
}

/// The names of the publish services and of the published collections `id` has a publish link in (the link, not
/// the collection's membership now, decides). A service the engine never named, or a collection that is gone,
/// has no name to match.
fn publish_link_names(cat: &Catalog, id: crate::PhotoId) -> (Vec<String>, Vec<String>) {
    let (mut services, mut collections) = (Vec::new(), Vec::new());
    for l in cat.remote_of(id).filter(|l| l.service == crate::remote::PUBLISH_SERVICE) {
        let Some((service, album)) = l.account_id.split_once('/') else { continue };
        if let Some(n) = cat.publish_service_name(service) {
            services.push(n.to_string());
        }
        if let Some(a) = album.parse::<u64>().ok().and_then(|a| cat.album(crate::AlbumId(a))) {
            collections.push(a.name.clone());
        }
    }
    (services, collections)
}

/// A text operator over the names of all of a photo's links: `isNot` is the opposite of `is`, not "some link isn't".
fn text_of_links(op: &str, names: &[String], want: &str) -> bool {
    match op {
        "isNot" => !names_op("is", names, want),
        _ => names_op(op, names, want),
    }
}

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().trim_start_matches("f/").trim_end_matches("mm").trim().parse().ok(),
        _ => None,
    }
}

/// [`num_op`] for a field stored as `f32` (aperture, focal length): the typed value is compared at
/// that precision, since 2.8f32 widened to `f64` is 2.7999999523, not 2.8.
fn num_op32(op: &str, have: Option<f32>, value: &Value) -> bool {
    let at32 = |v: &Value| number(v).map_or(Value::Null, |n| Value::from(f64::from(n as f32)));
    let value = match value {
        Value::Array(v) => Value::Array(v.iter().map(at32).collect()),
        v => at32(v),
    };
    num_op(op, have.map(f64::from), &value)
}

fn num_op(op: &str, have: Option<f64>, value: &Value) -> bool {
    if op == "between" {
        let (a, b) = match value {
            Value::Array(v) if v.len() == 2 => (number(&v[0]), number(&v[1])),
            _ => (None, None),
        };
        return matches!((have, a, b), (Some(h), Some(a), Some(b)) if h >= a.min(b) && h <= a.max(b));
    }
    let (Some(h), Some(w)) = (have, number(value)) else { return op == "isNot" && have.is_none() };
    match op {
        "is" => (h - w).abs() < 1e-6,
        "isNot" => (h - w).abs() >= 1e-6,
        "gte" => h >= w - 1e-9,
        "lte" => h <= w + 1e-9,
        "gt" => h > w,
        "lt" => h < w,
        _ => false,
    }
}

/// `landscape`, `portrait` or `square` (edges within 1 %) for a `w × h` frame; `None` when it has no area.
fn aspect((w, h): (f64, f64)) -> Option<&'static str> {
    if !(w > 0.0 && h > 0.0) {
        return None;
    }
    Some(if (w - h).abs() <= 0.01 * w.max(h) {
        "square"
    } else if w > h {
        "landscape"
    } else {
        "portrait"
    })
}

/// A shutter-speed rule's value in seconds: camera notation (`1/250`) or a number; an operand
/// that isn't a time becomes `null`, which matches nothing.
fn shutter_value(value: &Value) -> Value {
    let secs = |v: &Value| match v {
        Value::String(s) => crate::parse_shutter_seconds(s).map_or(Value::Null, Value::from),
        other => number(other).filter(|n| n.is_finite() && *n > 0.0).map_or(Value::Null, Value::from),
    };
    match value {
        Value::Array(a) => Value::Array(a.iter().map(secs).collect()),
        v => secs(v),
    }
}

/// Seconds in one "in the last…" unit: hours, days, weeks, months or years, in any case, singular
/// or plural; none means days. `None` for anything else, which the check refuses and the matcher
/// matches nothing with.
fn unit_secs(unit: &Value) -> Option<f64> {
    let day = 86_400.0;
    let name = match unit {
        Value::Null => return Some(day),
        Value::String(s) => s.trim().to_lowercase(),
        _ => return None,
    };
    match name.strip_suffix('s').unwrap_or(&name) {
        "hour" => Some(3600.0),
        "day" => Some(day),
        "week" => Some(7.0 * day),
        "month" => Some(30.4375 * day),
        "year" => Some(365.25 * day),
        _ => None,
    }
}

/// The longest "in the last…" span: 10,000 years, beyond any capture date ("ever").
const MAX_LAST_SECS: f64 = 10_000.0 * 365.25 * 86_400.0;

/// `value` for in-the-last rules: `{n, unit: days|weeks|months|years}` or a number of days, in
/// seconds. `None` for a zero, negative or unreadable `n`; a longer span than [`MAX_LAST_SECS`]
/// is that (so the arithmetic on it can't overflow).
fn last_secs(value: &Value) -> Option<i64> {
    let (n, unit) = match value {
        Value::Object(o) => (o.get("n").and_then(number)?, o.get("unit").unwrap_or(&Value::Null)),
        v => (number(v)?, &Value::Null),
    };
    let per = unit_secs(unit)?;
    let secs = n * per;
    if secs.is_nan() || secs <= 0.0 {
        return None;
    }
    Some(secs.min(MAX_LAST_SECS) as i64)
}

/// A number out of a photo's capture time (`2026-08-14T…`: 5..7 the month, 8..10 the day), when it has one.
/// A capture time stated only to the year or the month has no day (nor, for a year, a month): none, not the 1st.
fn capture_part(p: &Photo, at: std::ops::Range<usize>) -> Option<f64> {
    let captured = p.captured.as_deref()?;
    let known = match crate::dates::partial_capture(captured) {
        Some((_, month)) => at.start == 5 && month.is_some(),
        None => true,
    };
    if !known {
        return None;
    }
    captured.get(at).and_then(|n| n.parse::<u8>().ok()).filter(|n| *n > 0).map(f64::from)
}

/// Whether `have` holds the choice `want` (any case) for `is`, or lacks it for `isNot`; `none` is an empty list.
fn member(have: &[&str], want: &str, op: &str) -> bool {
    let has = if want.eq_ignore_ascii_case("none") { have.is_empty() } else { have.iter().any(|h| h.eq_ignore_ascii_case(want)) };
    has == (op == "is")
}

fn date_op(op: &str, have: Option<&str>, value: &Value) -> bool {
    if op == "isEmpty" {
        return have.is_none_or(str::is_empty);
    }
    let Some(h) = have.filter(|h| !h.is_empty()) else { return op == "notInLast" };
    // the rule's date as the check reads it (a space as the "T"); one it can't read as written
    let s = |v: &Value| v.as_str().map(|d| rule_date(d).unwrap_or_else(|_| d.trim().to_string())).unwrap_or_default();
    match op {
        // a prefix: 2026, 2026-04, 2026-04-12
        "is" => {
            let w = s(value);
            !w.is_empty() && h.starts_with(&w)
        }
        "after" => {
            let w = s(value);
            !w.is_empty() && h > w.as_str() && !h.starts_with(&w)
        }
        "before" => {
            let w = s(value);
            !w.is_empty() && h < w.as_str()
        }
        "between" => match value {
            Value::Array(v) if v.len() == 2 => {
                let (a, b) = (s(&v[0]), s(&v[1]));
                h >= a.as_str() && (h <= b.as_str() || h.starts_with(&b))
            }
            _ => false,
        },
        "inLast" | "notInLast" => {
            let Some(secs) = last_secs(value) else { return false };
            // a span reaching before year 0 is "ever": every dated photo is in it
            let Some(from) = crate::dates::shift_iso(&now(), -secs) else { return op == "inLast" };
            (h >= from.as_str()) == (op == "inLast")
        }
        op if CALENDAR_OPS.contains(&op) => calendar_op(op, h, &now()),
        _ => false,
    }
}

/// Whether the matcher can give a rule a meaning, from the rule alone (see [`RuleSet::unreadable`]; the collections an
/// Album rule names are looked at there).
fn unreadable_rule(field: &str, op: &str, value: &Value) -> bool {
    let Some(kind) = field_kind(field) else { return true };
    // an Album rule saved when Album was a number field (≥, between…) always matched as "isn't": `upgrade` rewrites
    // it, and the matcher keeps reading it that way; a plug-in's number field tested with an operator only text
    // has (contains…) is tested as text, while `is` and `isn't` stay numbers (a value that is none is unreadable)
    let text_on_plugin = kind == Kind::Number
        && plugin_field(field).is_some()
        && ops_for(Kind::Text).iter().any(|o| o.0 == op)
        && !ops_for(Kind::Number).iter().any(|o| o.0 == op);
    if kind != Kind::Album && !text_on_plugin && !ops_for(kind).iter().any(|o| o.0 == op) {
        return true;
    }
    if !takes_value(op) {
        return false;
    }
    match kind {
        Kind::Bool => bool_value(value).is_none(),
        Kind::Album => album_rule_id(value).is_none(),
        Kind::Number if !text_on_plugin => match value {
            Value::Array(a) if op == "between" && a.len() == 2 => a.iter().any(|v| number_problem(field, v).is_some()),
            _ if op == "between" => true,
            v => number_problem(field, v).is_some(),
        },
        // (reversed dates are a rule that matches nothing, which is a meaning)
        Kind::Date => date_problem(field, op, value).is_some_and(|(issue, _)| issue != Issue::DatesReversed),
        // a value that is none of the choices names no photo, which is a meaning too (so a colour label's custom name
        // that was removed or renamed is a rule that matches none, and `isn't` of it every photo: not read as unknown)
        Kind::Choice(_) => false,
        Kind::Text | Kind::Keywords | Kind::Number => match value {
            Value::String(s) => s.trim().is_empty(),
            // (a number or a yes/no is read as its text: `plugin:x/done is true` finds "true")
            Value::Number(_) | Value::Bool(_) => false,
            _ => true,
        },
    }
}

/// A rule's answer for one photo, in three values: a rule the matcher can't give a meaning answers "unknown", which is
/// neither a yes nor a no. Groups combine them as Kleene's logic does: a no in an all-group is a no whatever else is
/// unknown, a yes in an any-group is a yes, and the opposite of unknown is unknown, so a none-group (the opposite of
/// an any-group) around an unknown rule is unknown too. Only a yes lists a photo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tri {
    True,
    False,
    Unknown,
}

impl Tri {
    fn of(b: bool) -> Tri {
        if b { Tri::True } else { Tri::False }
    }

    fn not(self) -> Tri {
        match self {
            Tri::True => Tri::False,
            Tri::False => Tri::True,
            Tri::Unknown => Tri::Unknown,
        }
    }
}

/// How the matcher reads one rule, decided once per pass over many photos (never per photo).
#[derive(Debug)]
enum Reading {
    /// An ordinary rule: the matcher's answer is the answer.
    Read,
    /// A rule that can't be given a meaning (a field this build doesn't know, an operator the field lacks, a value
    /// that is none of its kind, an "isn't" of a collection that is gone or can't be read): unknown for every photo.
    Unknown,
    /// "In" a collection that is gone: nobody is, so no.
    False,
    /// "In" a smart album that can't be read as a whole: the photos it lists (its own rules answered in three values),
    /// kept in the [`Nested`] map of the pass.
    Nested(crate::AlbumId),
}

#[derive(Debug)]
enum Kid {
    Rule(Reading),
    Group(Plan),
}

/// A rule set read once for a pass ([`Walk::plan`]): what each rule and group of it answers by, beside the rules.
#[derive(Debug)]
pub(crate) struct Plan {
    mode: Match,
    kids: Vec<Kid>,
    /// Every rule in it is an ordinary one: the plain evaluation gives the same answer.
    plain: bool,
}

impl Plan {
    /// Every rule in it is an ordinary one: the plain evaluation gives the same answer.
    pub(crate) fn is_plain(&self) -> bool {
        self.plain
    }
}

/// The smart albums a pass tests that can't be read as a whole, each prepared as a filter of its own.
pub(crate) type Nested = std::collections::HashMap<crate::AlbumId, std::sync::Arc<crate::query::Prepared>>;

/// One look at a rule set, for a pass: which collections its rules lead to are gone or can't be read ([`Walk::degraded`]),
/// and, from that, how each rule is read ([`Walk::plan`]). Smart albums are looked at once each, and never deeper than
/// the evaluation goes ([`MAX_ALBUM_DEPTH`]).
#[derive(Default)]
pub(crate) struct Walk {
    /// How many smart albums are on the evaluation's stack where the walked rules are evaluated, the album they belong
    /// to included ([`Walk::at`]): the depth the albums below them are counted from.
    base: usize,
    /// The smart albums being looked at, outermost first (a loop is not looked at again). Only smart albums: that is
    /// what evaluation counts toward its depth.
    chain: Vec<crate::AlbumId>,
    /// The collection sets being looked at, to end a loop through one (a set holds no depth of its own).
    set_chain: Vec<crate::AlbumId>,
    /// What was found of each album already looked at.
    done: std::collections::HashMap<crate::AlbumId, bool>,
    /// The prepared filters of the smart albums that are read as "in it" only.
    subs: Nested,
}

/// How many smart albums are being evaluated on this thread right now (`0` outside an evaluation).
pub(crate) fn evaluating_depth() -> usize {
    EVALUATING.with_borrow(Vec::len)
}

impl Walk {
    /// A walk over rules that are evaluated with `base` smart albums on the evaluation's stack (the album they belong
    /// to counted): `evaluating_depth()` for a filter of someone's, one more for the rules of an album. A pass that
    /// reads rules in the middle of an evaluation continues its count instead of starting again.
    pub(crate) fn at(base: usize) -> Walk {
        Walk { base, ..Walk::default() }
    }

    /// Whether `id` is being looked at already (a loop).
    fn on_path(&self, id: crate::AlbumId) -> bool {
        self.chain.contains(&id) || self.set_chain.contains(&id)
    }

    /// Whether a smart album looked at now, below the ones on the chain, would be deeper than evaluation goes
    /// ([`MAX_ALBUM_DEPTH`] smart albums on the stack, the one asked about the last).
    fn too_deep(&self) -> bool {
        self.base + self.chain.len() + 1 > MAX_ALBUM_DEPTH
    }

    fn set_degraded(&mut self, rules: &RuleSet, cat: &Catalog) -> bool {
        rules.rules.iter().any(|r| self.rule_degraded(r, cat))
    }

    fn rule_degraded(&mut self, rule: &Rule, cat: &Catalog) -> bool {
        match rule {
            Rule::Group { group } => self.set_degraded(group, cat),
            Rule::Field { field, op, value } => {
                unreadable_rule(field, op, value) || (field == "album" && album_rule_id(value).is_some_and(|id| self.album_degraded(id, cat)))
            }
        }
    }

    /// Whether collection `id` is gone, or is a smart album that can't be read as a whole (a rule it can't read, a
    /// collection its rules or its album field test that is gone or can't be read in turn, a Memories day it can't
    /// read), or a collection set that holds one: what it holds then says nothing about who is not in it.
    pub(crate) fn album_degraded(&mut self, id: crate::AlbumId, cat: &Catalog) -> bool {
        let Some(album) = cat.album(id) else { return true };
        let smart = album.smart.is_some();
        if !smart && !album.folder {
            return false;
        }
        if let Some(known) = self.done.get(&id) {
            return *known;
        }
        // a loop is evaluated as holding nothing, and refused when edited: it is not looked at again here
        if self.on_path(id) {
            return false;
        }
        // (only smart albums count toward the depth: a set is no step of evaluation)
        if smart && self.too_deep() {
            return true;
        }
        if smart { &mut self.chain } else { &mut self.set_chain }.push(id);
        let bad = match album.smart.as_deref() {
            Some(filter) => {
                filter.memories_problem().is_some()
                    || filter.album.is_some_and(|a| self.album_degraded(a, cat))
                    || filter.rule_set.as_ref().is_some_and(|rs| self.set_degraded(rs, cat))
            }
            None => cat.folder_collections(id).to_vec().into_iter().any(|c| self.album_degraded(c, cat)),
        };
        if smart { &mut self.chain } else { &mut self.set_chain }.pop();
        self.done.insert(id, bad);
        bad
    }

    /// How a filter's album field reads, as a positive "in it": `(nothing is in it, the smart album that is read as
    /// "in it" only)`. A collection that is gone has nobody; a smart album that can't be read as a whole is the photos
    /// it lists ([`Reading::Nested`]), the same as an `album is` rule gives, so a view of it, its list and its count agree.
    pub(crate) fn album_field(&mut self, id: crate::AlbumId, cat: &Catalog) -> (bool, Option<crate::AlbumId>) {
        // (a collection that is gone: the same listing as a plain "in it" would give, nobody; said here as what it means)
        let Some(album) = cat.album(id) else { return (true, None) };
        if album.smart.is_some() && !self.chain.contains(&id) && self.album_degraded(id, cat) {
            return match self.sub(id, cat) {
                Some(()) => (false, Some(id)),
                None => (true, None),
            };
        }
        (false, None)
    }

    /// `rules` read for a pass. `negated`: the answer of the set is used as the opposite (it sits in a none-group, an
    /// odd number of times), where "in a collection that is gone" can't be taken for a plain no.
    pub(crate) fn plan(&mut self, rules: &RuleSet, cat: &Catalog, negated: bool) -> Plan {
        let inner = negated != (rules.mode == Match::None);
        let kids: Vec<Kid> = rules
            .rules
            .iter()
            .map(|r| match r {
                Rule::Group { group } => Kid::Group(self.plan(group, cat, inner)),
                Rule::Field { .. } => Kid::Rule(self.reading(r, cat, inner)),
            })
            .collect();
        let plain = kids.iter().all(|k| match k {
            Kid::Rule(r) => matches!(r, Reading::Read),
            Kid::Group(g) => g.plain,
        });
        Plan { mode: rules.mode, kids, plain }
    }

    fn reading(&mut self, rule: &Rule, cat: &Catalog, negated: bool) -> Reading {
        let Rule::Field { field, op, value } = rule else { return Reading::Read };
        if unreadable_rule(field, op, value) {
            return Reading::Unknown;
        }
        let Some(id) = (field == "album").then(|| album_rule_id(value)).flatten() else { return Reading::Read };
        // (an Album rule with any operator but "is" always meant "isn't")
        let is = op == "is";
        match cat.album(id) {
            // (not observable beside Unknown in a positive position, where no answer can change which photos end up
            // a yes; it is kept apart for what it says: nobody is in a collection that is gone)
            None if is && !negated => Reading::False,
            None => Reading::Unknown,
            Some(a) if (a.smart.is_some() || a.folder) && !self.on_path(id) && self.album_degraded(id, cat) => {
                if !is || negated {
                    Reading::Unknown
                } else if a.smart.is_some() {
                    self.sub(id, cat).map_or(Reading::False, |()| Reading::Nested(id))
                } else {
                    // a set is in when one of its collections is, each read on its own
                    Reading::Read
                }
            }
            Some(_) => Reading::Read,
        }
    }

    /// Prepare smart album `id`'s filter for being asked "is it in you" ([`Reading::Nested`]); `None` when it is deeper
    /// than evaluation goes. (That is a bound for the walk: evaluation cuts at the same depth and holds nothing there,
    /// so what a deeper album would have said can't show.)
    fn sub(&mut self, id: crate::AlbumId, cat: &Catalog) -> Option<()> {
        if self.subs.contains_key(&id) {
            return Some(());
        }
        let filter = cat.album(id)?.smart.as_deref()?;
        if self.too_deep() {
            return None;
        }
        self.chain.push(id);
        let prepared = filter.prepare_in(cat, self);
        self.chain.pop();
        self.subs.insert(id, std::sync::Arc::new(prepared));
        Some(())
    }

    /// What the walk found to prepare: the smart albums read as "in it" only.
    pub(crate) fn into_nested(self) -> Nested {
        self.subs
    }
}

impl Rule {
    /// Whether `p` meets the rule. A rule that can't be read is unknown, not a no: see [`RuleSet::matches`].
    pub fn matches(&self, p: &Photo, cat: &Catalog) -> bool {
        RuleSet { mode: Match::All, rules: vec![self.clone()] }.matches(p, cat)
    }

    /// The matcher's own answer for a rule it can read: a group is its set's, a rule its field's.
    pub(crate) fn eval(&self, p: &Photo, cat: &Catalog) -> bool {
        let (field, op, value) = match self {
            Rule::Group { group } => return group.eval(p, cat),
            Rule::Field { field, op, value } => (field.as_str(), op.as_str(), value),
        };
        let m = &p.meta;
        let want = lower(value);
        let text = |have: &str| text_op(op, have, &want);
        let yes = |have: bool| bool_value(value).is_some_and(|b| have == b);
        match field {
            "rating" => num_op(op, Some(p.rating as f64), value),
            "flag" => {
                let f = flag_name(p.flag);
                (f == want || (want == "picked" && f == "pick") || (want == "rejected" && f == "reject")) == (op == "is")
            }
            "label" => {
                let l = p.label.map_or("none", label_colour);
                // custom label names count too
                let named = p.label.is_some_and(|l| cat.custom_label_name(l).map_or(label_colour(l) == want, |n| folded(n) == want));
                (l == want || named) == (op == "is")
            }
            "kind" => (kind_name(p.kind) == want) == (op == "is"),
            "edited" => yes(p.is_edited()),
            "hasAdjustments" => yes(p.has_adjustments()),
            "lensCorrections" => yes(p.develop.optics.lens_profile),
            "removeCa" => yes(p.develop.optics.remove_ca),
            "hasPointColor" => yes(!p.develop.point_colors.is_empty()),
            "hdrEdit" => yes(p.develop.hdr.enabled),
            "developPreset" => {
                use crate::model::DevelopPreset as D;
                let state = match p.develop_preset() {
                    D::Default => "default",
                    D::Specified => "specified",
                    D::Custom => "custom",
                };
                (state == want) == (op == "is")
            }
            "hasAi" => yes(!ai_edits(p).is_empty()),
            "hasGenAi" => yes(ai_edits(p).contains(&"generativeFill")),
            "aiEdit" => member(&ai_edits(p), &want, op),
            "maskType" => member(&mask_types(p), &want, op),
            "manualRemove" => member(&remove_modes(p), &want, op),
            "hasGps" => yes(m.gps.is_some()),
            "virtualCopy" => yes(p.copy_of.is_some()),
            "copyName" => text(p.copy_name.as_deref().unwrap_or("")),
            "stacked" => yes(cat.stack_of(p.id).is_some()),
            "sameContent" => yes(cat.has_same_content(p)),
            // the original file is gone, as the engine last listed it ([`Catalog::set_missing_files`]);
            // a file not checked yet counts as present, a photo with no file never counts as missing
            "missingFile" => yes(cat.is_missing_file(p)),
            // what the file's header says; a photo not read yet (or a file that says nothing) has no depth, and
            // matches no rule on the mode or the profile (Lightroom's own name for no profile is Untagged)
            "bitsPerChannel" => num_op(op, p.meta.source_colour.as_ref().filter(|c| c.bits > 0).map(|c| f64::from(c.bits)), value),
            "sourceColorMode" => p.meta.source_colour.as_ref().is_some_and(|c| (c.model.id() == want) == (op == "is")),
            "sourceColorProfile" => p.meta.source_colour.as_ref().is_some_and(|c| text(if c.profile.is_empty() { "Untagged" } else { &c.profile })),
            "immich" => {
                let want = if want == "notlinked" { "notLinked" } else { want.as_str() };
                crate::query::immich_state_is(cat, p.id, want) == (op == "is")
            }
            "publishedVia" => text_of_links(op, &publish_link_names(cat, p.id).0, &want),
            "publishCollection" => text_of_links(op, &publish_link_names(cat, p.id).1, &want),
            "cropped" => yes(p.is_cropped()),
            "treatment" => {
                let t = if p.develop.treatment == lcc_develop::Treatment::Bw { "monochrome" } else { "color" };
                (t == want) == (op == "is")
            }
            "keywords" => names_op(op, &m.keywords, &want),
            "keywordCount" => num_op(op, Some(p.keyword_count() as f64), value),
            "person" => names_op(op, &p.people(), &want),
            "personCount" => num_op(op, Some(p.people().len() as f64), value),
            "faceCount" => num_op(op, Some(p.face_count() as f64), value),
            "text" => match cat.rule_text(p) {
                Some(have) => text_op_lowered(op, have, &want),
                None => text_op_lowered(op, &rule_text_of(p), &want),
            },
            "fileName" => text(&p.file_name),
            "extension" => text_op(op, p.extension(), want.trim_start_matches('.')),
            "duration" => num_op(op, p.duration.filter(|d| d.is_finite()), value),
            // megabytes (10⁶ bytes); a photo whose size isn't known (0) has none
            "fileSize" => num_op(op, (p.file_size > 0).then_some(p.file_size as f64 / 1e6), value),
            "filePath" => {
                // `/` and `\` both separate, whatever platform the catalog came from; demo photos have no path
                let path = match &p.source {
                    Source::File { path } => path.replace('\\', "/"),
                    Source::Demo { .. } => String::new(),
                };
                let want = want.replace('\\', "/");
                match op {
                    // the whole string, spaces included (not word by word like the other text fields)
                    "contains" => !want.trim().is_empty() && folded(&path).contains(want.trim()),
                    "notContains" => want.trim().is_empty() || !folded(&path).contains(want.trim()),
                    _ => text_op(op, &path, &want),
                }
            }
            "format" => text(&p.format),
            "title" => text(&m.title),
            "caption" => text(&m.caption),
            "altText" => text(&m.alt_text),
            "extendedDescription" => text(&m.extended_description),
            // the standard name (`red`), not a name the person gave the label
            "labelText" => text(p.label.map_or("", label_colour)),
            "iptcText" => text(&iptc_text_of(p)),
            "exifText" => text(&exif_text_of(p)),
            "hasSnapshots" => yes(p.versions.iter().any(|v| !v.auto)),
            "smartPreview" => yes(cat.has_smart_preview(p.id)),
            "city" => text(&m.city),
            "state" => text(&m.state),
            "country" => text(&m.country),
            "countryCode" => text(&m.country_code),
            "camera" => text(&m.camera),
            "lens" => text(&m.lens),
            "location" => text(&[m.location.as_str(), &m.city, &m.state, &m.country].join(" ")),
            "creator" => text(&m.creator),
            "sublocation" => text(&m.location),
            "usageTerms" => text(&m.usage_terms),
            "folder" => {
                let folder = match &p.source {
                    Source::File { path } => {
                        let path = path.replace('\\', "/");
                        path.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default()
                    }
                    Source::Demo { .. } => String::new(),
                };
                let want = want.replace('\\', "/");
                match op {
                    "contains" => !want.trim().is_empty() && folded(&folder).contains(want.trim()),
                    "notContains" => want.trim().is_empty() || !folded(&folder).contains(want.trim()),
                    _ => text_op(op, &folder, &want),
                }
            }
            // the shown frame: turned by the orientation and cut by the crop, as Lightroom's Width and Height
            "width" => num_op(op, Some(p.shown_size().0.round()), value),
            "height" => num_op(op, Some(p.shown_size().1.round()), value),
            "widthUncropped" => num_op(op, Some(p.uncropped_size().0), value),
            "heightUncropped" => num_op(op, Some(p.uncropped_size().1), value),
            "longEdgeUncropped" | "shortEdgeUncropped" => {
                let (w, h) = p.uncropped_size();
                num_op(op, Some(if field == "longEdgeUncropped" { w.max(h) } else { w.min(h) }), value)
            }
            "megapixelsUncropped" => {
                let (w, h) = p.uncropped_size();
                num_op(op, Some(w * h / 1e6), value)
            }
            "copyright" => text(&m.copyright),
            "copyrightStatus" => {
                let want = crate::CopyrightStatus::parse(&want);
                (want == Some(m.copyright_status)) == (op == "is")
            }
            // a partial capture time (`1983-04`) stands for the start of its period
            "captureDate" => date_op(op, p.captured.as_deref().map(crate::dates::capture_start).as_deref(), value),
            "importDate" => date_op(op, Some(&p.imported), value),
            "editDate" => date_op(op, p.edited.as_deref(), value),
            // a photo never exported (or reset) has no date, so no date rule matches it, "isn't in the last" included
            "lastExported" => match p.exported.as_deref() {
                Some(at) => date_op(op, Some(at), value),
                None => op == "isEmpty",
            },
            // the month and the day of the month a photo was taken, whatever the year (issue #1135: "on this day")
            "captureMonth" => num_op(op, capture_part(p, 5..7), value),
            "captureDay" => num_op(op, capture_part(p, 8..10), value),
            // (the shown shutter text, not the exact time kept for export: a rule matches the value the photo
            // shows, `1/3` or `0.3571`, at every op, including `is` and the edges of a range)
            "shutterSpeed" => num_op(op, crate::parse_shutter_seconds(&m.shutter), &shutter_value(value)),
            "iso" => num_op(op, m.iso.map(|v| v as f64), value),
            "flash" => yes(m.flash.unwrap_or(false)),
            "exposureBias" => num_op32(op, m.exposure_bias, value),
            "cameraSerial" => text(m.serial()),
            "aperture" => num_op32(op, m.aperture, value),
            "focalLength" => num_op32(op, m.focal_mm, value),
            "longEdge" | "shortEdge" => {
                let (w, h) = p.shown_size();
                num_op(op, Some(if field == "longEdge" { w.max(h) } else { w.min(h) }.round()), value)
            }
            "aspect" => (aspect(p.shown_size()) == Some(want.as_str())) == (op == "is"),
            "megapixels" => {
                let (w, h) = p.shown_size();
                num_op(op, Some(w * h / 1e6), value)
            }
            "processVersion" => num_op(op, Some(f64::from(p.develop.process.0)), value),
            "vignettingReference" => crate::query::vignetting_reference_is(cat, p.id, &want) == (op == "is"),
            "sharpness" => num_op(op, p.analysis.map(|a| a.sharpness as f64), value),
            "bestOfGroup" => yes(p.analysis.is_some_and(|a| a.best || a.group.is_none())),
            "clipped" => num_op(op, p.analysis.map(|a| a.clipped as f64), value),
            "eyesOpen" => num_op(op, p.analysis.and_then(|a| a.eyes_open).map(|v| v as f64), value),
            "aesthetic" => num_op(op, p.analysis.and_then(|a| a.aesthetic).map(|v| v as f64), value),
            "cullScore" => num_op(op, p.analysis.and_then(|a| a.cull_score).map(|v| v as f64), value),
            "aiAesthetic" => num_op(op, p.analysis.and_then(|a| a.ai_aesthetic).map(|v| v as f64), value),
            "suggestedStars" => num_op(op, p.analysis.and_then(|a| a.suggested).map(f64::from), value),
            "cullBadge" => {
                let have = p.cull_report.as_deref().map(crate::CullReport::badge_key);
                match op {
                    "is" => have == Some(want.as_str()),
                    "isNot" => have != Some(want.as_str()),
                    _ => false,
                }
            }
            "subjectFocus" => num_op(op, p.cull_report.as_deref().filter(|r| r.is_measured()).map(|r| f64::from(r.subject_focus)), value),
            "eyeFocus" => num_op(op, p.cull_report.as_deref().and_then(|r| r.eye_focus).map(f64::from), value),
            "eyesState" => {
                let have = p.cull_report.as_deref().filter(|r| r.is_measured()).map(|r| r.eyes.as_str());
                match op {
                    "is" => have == Some(want.as_str()),
                    "isNot" => have != Some(want.as_str()),
                    _ => false,
                }
            }
            "misfireScore" => num_op(op, p.cull_report.as_deref().filter(|r| r.is_measured()).map(|r| f64::from(r.misfire)), value),
            "underexposedScore" => num_op(op, p.cull_report.as_deref().filter(|r| r.is_measured()).map(|r| f64::from(r.underexposed)), value),
            "overexposedScore" => num_op(op, p.cull_report.as_deref().filter(|r| r.is_measured()).map(|r| f64::from(r.overexposed)), value),
            "documentScore" => num_op(op, p.cull_report.as_deref().filter(|r| r.is_measured()).map(|r| f64::from(r.document)), value),
            // (a scan nothing was scored for has no score to compare: none, as for a photo never scanned)
            "qualityScore" => num_op(op, p.analysis.and_then(|a| a.quality).filter(QualityScan::has_score).map(|q| f64::from(q.score)), value),
            "qualitySharpness" => num_op(op, p.analysis.and_then(|a| a.quality).map(|q| f64::from(q.sharpness)), value),
            "qualityNoise" => num_op(op, p.analysis.and_then(|a| a.quality).map(|q| f64::from(q.noise)), value),
            "qualityExposure" => num_op(op, p.analysis.and_then(|a| a.quality).map(|q| f64::from(q.exposure)), value),
            "qualityCompression" => num_op(op, p.analysis.and_then(|a| a.quality).and_then(|q| q.compression).map(f64::from), value),
            "qualityVerdict" => {
                // (`want` is the value lowercased already; a photo no scan scored has no verdict,
                // so it is not any of the three and it is every one of them's `isNot`)
                let have = p.analysis.and_then(|a| a.quality).map(|q| q.verdict.as_str());
                match op {
                    "is" => have == Some(want.as_str()),
                    "isNot" => have != Some(want.as_str()),
                    _ => false,
                }
            }
            "album" => {
                let id = album_rule_id(value);
                // a smart album's photos are its matches; one being evaluated (a loop) holds none
                // (read once with the rule set: a collection that is gone or unreadable makes the set unreadable)
                id.is_some_and(|a| cat.album_contains_nested(a, p)) == (op == "is")
            }
            f => match plugin_field(f) {
                // a number field compares as a number (a rule saved with a text operator still
                // tests the text); an absent field has no value
                Some(key) if is_numeric_plugin_field(key) && ops_for(Kind::Number).iter().any(|o| o.0 == op) => {
                    num_op(op, p.plugin_fields.get(key).and_then(number).filter(|n| n.is_finite()), value)
                }
                // text rules over the field's value; an absent field is empty
                Some(key) => text(&p.plugin_fields.get(key).map(plugin_value_text).unwrap_or_default()),
                None => false,
            },
        }
    }
}

impl RuleSet {
    /// Whether `p` meets the rules. A rule the matcher can't give a meaning (a field this build doesn't know, an
    /// operator the field lacks, a value that is none of its kind, an "isn't" of a collection that is gone) answers
    /// "unknown", and groups combine the three answers as Kleene's logic does ([`Tri`]): a photo another rule of an
    /// any-group meets is still listed, one an all-group's other rule rules out is out, and a none-group or an
    /// "isn't" around an unknown rule lists nothing instead of everyone. Only a yes lists a photo.
    ///
    /// Read once per call: a pass over many photos reads the rules once ([`crate::Filter`]'s queries do).
    pub fn matches(&self, p: &Photo, cat: &Catalog) -> bool {
        let mut walk = Walk::at(evaluating_depth());
        let plan = walk.plan(self, cat, false);
        let nested = walk.into_nested();
        self.eval3(&plan, &nested, p, cat) == Tri::True
    }

    /// The matcher's own answer for a set it can read throughout (a pass over many photos asks once).
    pub(crate) fn eval(&self, p: &Photo, cat: &Catalog) -> bool {
        if self.rules.is_empty() {
            return self.mode != Match::Any;
        }
        match self.mode {
            Match::All => self.rules.iter().all(|r| r.eval(p, cat)),
            Match::Any => self.rules.iter().any(|r| r.eval(p, cat)),
            Match::None => !self.rules.iter().any(|r| r.eval(p, cat)),
        }
    }

    /// The answer in three values, by how each rule was read for the pass ([`Walk::plan`]).
    pub(crate) fn eval3(&self, plan: &Plan, nested: &Nested, p: &Photo, cat: &Catalog) -> Tri {
        if self.rules.is_empty() {
            return Tri::of(self.mode != Match::Any);
        }
        let answer = |rule: &Rule, kid: &Kid| match (rule, kid) {
            (Rule::Group { group }, Kid::Group(plan)) => group.eval3(plan, nested, p, cat),
            (rule, Kid::Rule(Reading::Read)) => Tri::of(rule.eval(p, cat)),
            (_, Kid::Rule(Reading::False)) => Tri::False,
            (_, Kid::Rule(Reading::Nested(id))) => Tri::of(cat.member_of_unreadable(*id, p, nested)),
            _ => Tri::Unknown,
        };
        // (stops at the first answer that settles the group)
        let mut unknown = false;
        let (settles, otherwise) = match plan.mode {
            Match::All => (Tri::False, Tri::True),
            Match::Any | Match::None => (Tri::True, Tri::False),
        };
        let mut result = None;
        for (rule, kid) in self.rules.iter().zip(&plan.kids) {
            match answer(rule, kid) {
                t if t == settles => {
                    result = Some(settles);
                    break;
                }
                Tri::Unknown => unknown = true,
                _ => {}
            }
        }
        let any_or_all = result.unwrap_or(if unknown { Tri::Unknown } else { otherwise });
        if plan.mode == Match::None { any_or_all.not() } else { any_or_all }
    }

    /// How deep the groups nest: 1 for rules with no group in them. Counted without recursion, so a set nested thousands of
    /// levels deep (a replayed log, a direct op) can be asked.
    pub fn nesting(&self) -> usize {
        let mut deepest = 0;
        let mut open = vec![(self, 1usize)];
        while let Some((set, level)) = open.pop() {
            deepest = deepest.max(level);
            open.extend(set.rules.iter().filter_map(|r| match r {
                Rule::Group { group } => Some((group, level.saturating_add(1))),
                Rule::Field { .. } => None,
            }));
        }
        deepest
    }

    /// Whether some rule (nested groups included) can't be given a meaning, or tests a collection that is gone or a
    /// smart album that can't be read in turn. Such a rule answers "unknown" ([`RuleSet::matches`]), or, for "is in" a
    /// collection that is gone, no. [`RuleSet::check`] reports these (and more) to people.
    pub fn unreadable(&self, cat: &Catalog) -> bool {
        Walk::at(evaluating_depth()).set_degraded(self, cat)
    }

    /// Whether matches depend on the clock ("in the last…" rules, nested groups included): the
    /// same photos can enter or leave the set without any catalog change.
    pub fn depends_on_now(&self) -> bool {
        self.rules.iter().any(|r| match r {
            Rule::Group { group } => group.depends_on_now(),
            Rule::Field { op, .. } => op == "inLast" || op == "notInLast" || CALENDAR_OPS.contains(&op.as_str()),
        })
    }

    /// Whether a rule (nested groups included) tests `field`.
    pub fn reads(&self, field: &str) -> bool {
        self.rules.iter().any(|r| match r {
            Rule::Group { group } => group.reads(field),
            Rule::Field { field: f, .. } => f == field,
        })
    }

    /// Bring rules saved by older versions up to date, keeping what they meant: an Album rule with
    /// an operator from when Album was a number field (≥, between…) always matched as "isn't", and
    /// now says so. Commands and the editor apply it before checking.
    pub fn upgrade(&mut self) {
        for rule in &mut self.rules {
            match rule {
                Rule::Group { group } => group.upgrade(),
                Rule::Field { field, op, .. } if field == "album" && op != "is" && op != "isNot" => *op = "isNot".into(),
                Rule::Field { .. } => {}
            }
        }
    }

    /// The rules that can't mean anything, in order: an unknown field, an operator the field
    /// doesn't have, a value that isn't one of the field's (a number, a date, a choice, yes or
    /// no, an album that exists and isn't a folder…), text with nothing to look for, an empty group. Commands refuse a rule
    /// set with problems; the editor shows them. `cat` knows the albums and colour-label names.
    pub fn check(&self, cat: &Catalog) -> Vec<Problem> {
        self.check_for(cat, None)
    }

    /// [`RuleSet::check`] for the rules of smart album `owner` (`None`: a new album or a filter),
    /// which also refuses an Album rule that would make `owner` include itself.
    pub fn check_for(&self, cat: &Catalog, owner: Option<crate::AlbumId>) -> Vec<Problem> {
        let mut out = Vec::new();
        self.check_into(cat, owner, &mut Vec::new(), &mut out);
        out
    }

    /// The albums the Album rules test, groups included, in order.
    pub fn albums_tested(&self) -> Vec<crate::AlbumId> {
        let mut out = Vec::new();
        for rule in &self.rules {
            match rule {
                Rule::Group { group } => out.extend(group.albums_tested()),
                Rule::Field { field, value, .. } if field == "album" => out.extend(album_rule_id(value)),
                Rule::Field { .. } => {}
            }
        }
        out
    }

    fn check_into(&self, cat: &Catalog, owner: Option<crate::AlbumId>, path: &mut Vec<usize>, out: &mut Vec<Problem>) {
        for (i, rule) in self.rules.iter().enumerate() {
            path.push(i);
            match rule {
                Rule::Group { group } if group.rules.is_empty() => {
                    out.push(Problem { path: path.clone(), field: None, issue: Issue::EmptyGroup, message: "an empty group".into() })
                }
                Rule::Group { group } => group.check_into(cat, owner, path, out),
                Rule::Field { field, op, value } => {
                    if let Some((issue, message)) = field_problem(field, op, value, cat, owner) {
                        out.push(Problem { path: path.clone(), field: Some(field.clone()), issue, message });
                    }
                }
            }
            path.pop();
        }
    }

    /// The Album rules (groups included) that test a smart collection whose own rules need fixing, as
    /// [`Issue::UnreadableAlbum`] problems at the rule's place. Not part of [`RuleSet::check_for`]: what is wrong is in
    /// the other collection, and fixing it is not something this collection's own editor can do.
    pub(crate) fn nested_problems(&self, cat: &Catalog) -> Vec<Problem> {
        let mut out = Vec::new();
        self.nested_into(cat, &mut Vec::new(), &mut out);
        out
    }

    fn nested_into(&self, cat: &Catalog, path: &mut Vec<usize>, out: &mut Vec<Problem>) {
        for (i, rule) in self.rules.iter().enumerate() {
            path.push(i);
            match rule {
                Rule::Group { group } => group.nested_into(cat, path, out),
                Rule::Field { field, value, .. } if field == "album" => {
                    if album_rule_id(value).is_some_and(|id| cat.smart_album_needs_fixing(id)) {
                        let message = format!("collection {value} is a smart collection whose rules need fixing");
                        out.push(Problem { path: path.clone(), field: Some(field.clone()), issue: Issue::UnreadableAlbum, message });
                    }
                }
                Rule::Field { .. } => {}
            }
            path.pop();
        }
    }

    /// A short readable summary ("rating is ≥ 3 and keywords contains travel").
    pub fn describe(&self) -> String {
        self.describe_in(None)
    }

    /// [`RuleSet::describe`] naming the albums Album rules test ("album isn't “Excluded
    /// Photos”"); one that is gone shows as `#9`.
    pub fn describe_with(&self, cat: &Catalog) -> String {
        self.describe_in(Some(cat))
    }

    fn describe_in(&self, cat: Option<&Catalog>) -> String {
        let join = match self.mode {
            Match::All => " and ",
            Match::Any => " or ",
            Match::None => " nor ",
        };
        let parts: Vec<String> = self
            .rules
            .iter()
            .map(|r| match r {
                Rule::Group { group } => format!("({})", group.describe_in(cat)),
                Rule::Field { field, op, value } => {
                    let label = field_label(field).unwrap_or(field).to_lowercase();
                    let op = field_kind(field).and_then(|k| ops_for(k).iter().find(|o| o.0 == op)).map_or(op.as_str(), |o| o.1);
                    let v = match value {
                        _ if field == "album" && cat.is_some() => album_name(value, cat),
                        _ if field_kind(field) == Some(Kind::Bool) => {
                            bool_value(value).map_or_else(|| value.to_string(), |b| bool_label(b).to_lowercase())
                        }
                        Value::String(s) => choice_label(field, s).map_or_else(|| s.clone(), str::to_lowercase),
                        Value::Null => String::new(),
                        Value::Object(o) => format!(
                            "{} {}",
                            o.get("n").map(|n| n.to_string()).unwrap_or_default(),
                            o.get("unit").and_then(Value::as_str).unwrap_or("days")
                        ),
                        Value::Array(a) => a.iter().map(|x| x.as_str().map_or_else(|| x.to_string(), str::to_string)).collect::<Vec<_>>().join(" – "),
                        other => other.to_string(),
                    };
                    format!("{label} {op} {v}").trim().to_string()
                }
            })
            .collect();
        let s = parts.join(join);
        if self.mode == Match::None { format!("none of: {s}") } else { s }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Analysis, ColorLabel, Flag, PhotoId, Source};
    use serde_json::json;

    fn photo(id: u64) -> Photo {
        let mut p = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, "IMG_0042.CR2", "CR2", 6000, 4000, "2026-09-20T10:00:00");
        p.rating = 4;
        p.flag = Flag::Pick;
        p.label = Some(ColorLabel::Red);
        p.captured = Some("2026-08-14T18:30:00".into());
        p.meta.keywords = vec!["travel|italy|rome".into(), "food".into()];
        p.meta.camera = "Model X2".into();
        p.meta.iso = Some(1600);
        p.meta.aperture = Some(2.8);
        p
    }

    fn rs(v: serde_json::Value) -> RuleSet {
        serde_json::from_value(v).unwrap()
    }

    /// P1.4: the location parts, people, folder, shutter speed, size, aspect ratio and treatment
    /// are rule fields too; nested any/all groups combine them.
    #[test]
    fn location_people_folder_exposure_and_shape_fields() {
        let cat = Catalog::new();
        let mut p = photo(1);
        p.meta.city = "Rome".into();
        p.meta.country = "Italy".into();
        p.meta.shutter = "1/250".into();
        p.meta.regions.push(lcc_meta::Region {
            rect: lcc_meta::Rect { x0: 0.1, y0: 0.1, x1: 0.2, y1: 0.2 },
            kind: lcc_meta::RegionKind::Face,
            name: Some("Anna Rossi".into()),
            description: None,
        });
        p.source = Source::File { path: "/pics/2026/Trip/IMG_0042.CR2".into() };
        let m = |v: serde_json::Value| rs(v).matches(&p, &cat);
        assert!(m(json!({"rules": [{"field": "city", "op": "is", "value": "rome"}, {"field": "country", "op": "contains", "value": "ital"}]})));
        assert!(m(json!({"rules": [{"field": "person", "op": "contains", "value": "anna"}]})));
        assert!(!m(json!({"rules": [{"field": "person", "op": "isEmpty"}]})));
        assert!(m(json!({"rules": [{"field": "folder", "op": "endsWith", "value": "/trip"}]})));
        assert!(m(json!({"rules": [{"field": "shutterSpeed", "op": "lt", "value": 0.01}]})));
        assert!(m(json!({"rules": [{"field": "width", "op": "is", "value": 6000}, {"field": "aspect", "op": "is", "value": "landscape"}]})));
        assert!(m(json!({"rules": [{"field": "treatment", "op": "is", "value": "color"}]})));
        // all of (city is Rome, any of (person Bob, iso ≥ 800))
        assert!(m(json!({"rules": [
            {"field": "city", "op": "is", "value": "rome"},
            {"group": {"match": "any", "rules": [{"field": "person", "op": "contains", "value": "bob"}, {"field": "iso", "op": "gte", "value": 800}]}}
        ]})));
    }

    /// Aperture and focal length are stored as `f32`: f/2.8 is 2.7999999523 and f/6.3 is
    /// 6.3000001907 once widened, yet a rule must count each at the value typed.
    #[test]
    fn aperture_and_focal_rules_compare_at_the_stored_precision() {
        let cat = Catalog::new();
        let mut p = photo(1);
        p.meta.focal_mm = Some(5.6);
        let mut p63 = photo(2);
        p63.meta.aperture = Some(6.3);
        let m = |p: &Photo, field: &str, op: &str, value: serde_json::Value| {
            rs(json!({"rules": [{"field": field, "op": op, "value": value}]})).matches(p, &cat)
        };
        assert!(m(&p, "aperture", "gte", json!(2.8)), "≥ 2.8 includes f/2.8");
        assert!(m(&p, "aperture", "lte", json!("f/2.8")), "≤ 2.8 includes f/2.8");
        assert!(m(&p, "aperture", "is", json!(2.8)), "is 2.8");
        assert!(m(&p, "aperture", "between", json!([2.8, 4])), "between 2.8 and 4 includes f/2.8");
        assert!(!m(&p, "aperture", "lt", json!(2.8)), "< 2.8 leaves out f/2.8");
        assert!(!m(&p, "aperture", "gt", json!(2.8)), "> 2.8 leaves out f/2.8");
        assert!(!m(&p, "aperture", "isNot", json!(2.8)), "isNot 2.8");
        assert!(m(&p63, "aperture", "lte", json!(6.3)), "≤ 6.3 includes f/6.3");
        assert!(m(&p63, "aperture", "between", json!([4, 6.3])), "between 4 and 6.3 includes f/6.3");
        assert!(!m(&p63, "aperture", "gt", json!(6.3)), "> 6.3 leaves out f/6.3");
        assert!(m(&p, "focalLength", "gte", json!("5.6mm")), "≥ 5.6 mm includes 5.6 mm");
        assert!(!m(&p, "focalLength", "lt", json!(5.6)), "< 5.6 mm leaves out 5.6 mm");
        assert!(!m(&p, "aperture", "gte", json!(1e300)), "a number too large for f32 matches nothing");
    }

    /// An accented letter is one character in typed text (NFC) and a letter plus a combining accent in a macOS file
    /// name (NFD). A text rule matches either way round.
    #[test]
    fn text_rules_match_accented_text_in_either_unicode_form() {
        let cat = Catalog::new();
        let composed = "\u{d3}scar Espa\u{f1}a"; // Ó, ñ as one character each
        let decomposed = "O\u{301}scar Espan\u{303}a"; // O + ◌́, n + ◌̃
        for (stored, typed) in [(decomposed, composed), (composed, decomposed)] {
            let mut p = photo(1);
            p.source = Source::File { path: format!("/Photos/{stored} 2026/IMG_1.CR2") };
            p.meta.caption = format!("Visit {stored}");
            p.meta.keywords = vec![format!("Trips|{stored}")];
            let first = typed.split(' ').next().unwrap();
            let m = |field: &str, op: &str, value: &str| rs(json!({"rules": [{"field": field, "op": op, "value": value}]})).matches(&p, &cat);
            assert!(m("folder", "contains", first), "folder {stored:?} contains {first:?}");
            assert!(!m("folder", "notContains", first), "folder notContains {first:?}");
            assert!(m("filePath", "contains", &format!("/{typed} 2026/")), "file path");
            assert!(m("caption", "contains", typed), "caption");
            assert!(m("text", "contains", first), "any searchable text");
            assert!(m("keywords", "is", typed), "one level of a keyword");
            assert!(m("folder", "endsWith", &format!("{typed} 2026")), "folder ends with");
        }
    }

    #[test]
    fn fields_ops_and_groups() {
        let cat = Catalog::new();
        let p = photo(1);
        let yes = |v: serde_json::Value| assert!(rs(v.clone()).matches(&p, &cat), "{v}");
        let no = |v: serde_json::Value| assert!(!rs(v.clone()).matches(&p, &cat), "{v}");
        yes(json!({"rules": [{"field": "rating", "op": "gte", "value": 3}, {"field": "flag", "op": "is", "value": "pick"}]}));
        no(json!({"rules": [{"field": "rating", "op": "gt", "value": 4}]}));
        yes(json!({"match": "any", "rules": [{"field": "rating", "op": "is", "value": 1}, {"field": "label", "op": "is", "value": "red"}]}));
        no(json!({"match": "none", "rules": [{"field": "label", "op": "is", "value": "red"}]}));
        yes(json!({"rules": [{"field": "keywords", "op": "is", "value": "italy"}]}));
        yes(
            json!({"rules": [{"field": "keywords", "op": "contains", "value": "ROME"}, {"field": "keywords", "op": "notContains", "value": "beach"}]}),
        );
        no(json!({"rules": [{"field": "keywords", "op": "isEmpty"}]}));
        yes(json!({"rules": [{"field": "fileName", "op": "startsWith", "value": "img_"}, {"field": "fileName", "op": "endsWith", "value": ".cr2"}]}));
        // file path: the whole string (spaces included), either separator, case-insensitive
        let mut fp = photo(3);
        fp.source = Source::File { path: "D:\\Photos\\Lake Como Wedding-Day\\2026\\IMG_0042.CR2".into() };
        let fpm = |v: serde_json::Value| rs(v).matches(&fp, &cat);
        assert!(fpm(json!({"rules": [{"field": "filePath", "op": "contains", "value": "/Lake Como Wedding-Day/"}]})));
        assert!(!fpm(json!({"rules": [{"field": "filePath", "op": "contains", "value": "/Como Lake/"}]})));
        assert!(!fpm(json!({"rules": [{"field": "filePath", "op": "contains", "value": "Wedding Day"}]})));
        assert!(fpm(json!({"rules": [{"field": "filePath", "op": "notContains", "value": "/Other/"}]})));
        assert!(fpm(json!({"rules": [{"field": "filePath", "op": "startsWith", "value": "d:/photos/"}]})));
        no(json!({"rules": [{"field": "filePath", "op": "contains", "value": "/Lake/"}]})); // demo photo has no path
        yes(json!({"rules": [{"field": "filePath", "op": "isEmpty"}]}));
        yes(json!({"rules": [{"field": "camera", "op": "contains", "value": "x2"}, {"field": "title", "op": "isEmpty"}]}));
        yes(json!({"rules": [{"field": "iso", "op": "between", "value": [800, 3200]}, {"field": "aperture", "op": "lte", "value": "f/4"}]}));
        // flash, exposure bias and camera serial (ported from upstream #3821): unrecorded is "no flash", no bias, empty
        no(json!({"rules": [{"field": "flash", "op": "is", "value": true}]}));
        no(json!({"rules": [{"field": "exposureBias", "op": "lt", "value": 0}]}));
        no(json!({"rules": [{"field": "cameraSerial", "op": "contains", "value": "x2"}]}));
        let mut fl = photo(2);
        fl.meta.flash = Some(true);
        fl.meta.exposure_bias = Some(-0.67);
        fl.meta.camera_serial = "SN-X2".into();
        let flm = |v: serde_json::Value| rs(v).matches(&fl, &cat);
        assert!(flm(json!({"rules": [{"field": "flash", "op": "is", "value": true}]})));
        assert!(!flm(json!({"rules": [{"field": "flash", "op": "is", "value": false}]})));
        assert!(flm(json!({"rules": [{"field": "exposureBias", "op": "lt", "value": 0}]})));
        assert!(flm(json!({"rules": [{"field": "exposureBias", "op": "between", "value": [-1.0, -0.3]}]})));
        assert!(flm(json!({"rules": [{"field": "cameraSerial", "op": "contains", "value": "x2"}]})));
        assert_eq!(field_group("exposureBias"), Some("Camera Info"));
        yes(json!({"rules": [{"field": "megapixels", "op": "gte", "value": 24}]}));
        yes(
            json!({"rules": [{"field": "captureDate", "op": "is", "value": "2026-08"}, {"field": "captureDate", "op": "before", "value": "2026-09-01"}]}),
        );
        yes(json!({"rules": [{"field": "captureDate", "op": "between", "value": ["2026-08-01", "2026-08"]}]}));
        no(json!({"rules": [{"field": "captureDate", "op": "after", "value": "2026-08"}]}));
        yes(json!({"rules": [{"field": "kind", "op": "isNot", "value": "video"}, {"field": "edited", "op": "is", "value": false}]}));
        // copyright status (unknown until set)
        yes(json!({"rules": [{"field": "copyrightStatus", "op": "is", "value": "unknown"}]}));
        no(json!({"rules": [{"field": "copyrightStatus", "op": "is", "value": "copyrighted"}]}));
        let mut pd = photo(2);
        pd.meta.copyright_status = crate::CopyrightStatus::PublicDomain;
        assert!(rs(json!({"rules": [{"field": "copyrightStatus", "op": "is", "value": "publicDomain"}]})).matches(&pd, &cat));
        assert!(rs(json!({"rules": [{"field": "copyrightStatus", "op": "isNot", "value": "copyrighted"}]})).matches(&pd, &cat));
        // nested: rating ≥ 4 and (label is blue or keywords contain food)
        yes(json!({"rules": [{"field": "rating", "op": "gte", "value": 4}, {"group": {"match": "any", "rules": [
            {"field": "label", "op": "is", "value": "blue"}, {"field": "keywords", "op": "contains", "value": "food"}]}}]}));
        // in the last N days, relative to now
        set_now(Some("2026-09-01T00:00:00".into()));
        yes(json!({"rules": [{"field": "captureDate", "op": "inLast", "value": {"n": 30, "unit": "days"}}]}));
        no(json!({"rules": [{"field": "captureDate", "op": "inLast", "value": {"n": 1, "unit": "weeks"}}]}));
        yes(json!({"rules": [{"field": "captureDate", "op": "notInLast", "value": 7}]}));
        set_now(None);
        // calendar spans: weeks start on Monday
        for (now, yes_ops, no_ops) in [
            ("2026-08-14T23:00:00", vec!["today", "thisWeek", "thisMonth", "thisYear"], vec!["yesterday"]),
            ("2026-08-15T08:00:00", vec!["yesterday", "thisWeek", "thisMonth", "thisYear"], vec!["today"]),
            ("2026-08-17T08:00:00", vec!["thisMonth", "thisYear"], vec!["today", "yesterday", "thisWeek"]),
            ("2026-09-01T08:00:00", vec!["thisYear"], vec!["thisMonth", "thisWeek"]),
            ("2027-08-14T08:00:00", vec![], vec!["thisYear", "thisWeek", "yesterday"]),
        ] {
            set_now(Some(now.into()));
            for op in yes_ops {
                yes(json!({"rules": [{"field": "captureDate", "op": op}]}));
            }
            for op in no_ops {
                no(json!({"rules": [{"field": "captureDate", "op": op}]}));
            }
        }
        set_now(None);
        assert!(rs(json!({"rules": [{"field": "captureDate", "op": "today"}]})).depends_on_now());
        assert!(rs(json!({"rules": [{"field": "captureDate", "op": "today"}]})).check(&cat).is_empty());
        // an empty rule list: all → everything, any → nothing
        yes(json!({"rules": []}));
        no(json!({"match": "any", "rules": []}));
    }

    /// G19: plug-in metadata fields are rule fields (`plugin:<id>/<key>`, text operators) and part of
    /// Any Searchable Text; a photo without the field has it empty.
    #[test]
    fn plugin_fields_are_searchable() {
        let cat = Catalog::new();
        let mut p = photo(1);
        p.plugin_fields.insert("com.ex.jobs/job".into(), json!("J-2026-17"));
        p.plugin_fields.insert("com.ex.jobs/delivered".into(), json!(true));
        let bare = photo(2);
        let field = plugin_field_id("com.ex.jobs", "job");
        assert_eq!(field, "plugin:com.ex.jobs/job");
        let r = |op: &str, v: serde_json::Value| rs(json!({"rules": [{"field": field, "op": op, "value": v}]}));
        assert!(r("contains", json!("j-2026")).matches(&p, &cat));
        assert!(!r("contains", json!("j-2026")).matches(&bare, &cat));
        assert!(r("isEmpty", json!(null)).matches(&bare, &cat));
        assert!(rs(json!({"rules": [{"field": "plugin:com.ex.jobs/delivered", "op": "is", "value": "true"}]})).matches(&p, &cat));
        assert!(rs(json!({"rules": [{"field": "text", "op": "contains", "value": "J-2026-17"}]})).matches(&p, &cat), "any searchable text");
        assert!(r("contains", json!("x")).check(&cat).is_empty(), "a valid rule");
        let f = crate::Filter { text: "j-2026".into(), ..Default::default() };
        assert!(f.matches(&p, &cat) && !f.matches(&bare, &cat), "the filter bar's text search");
        let f = crate::Filter { text: "job:2026-17".into(), ..Default::default() };
        assert!(f.matches(&p, &cat) && !f.matches(&bare, &cat), "a field by its key");
        assert!(plugin_field("plugin:/x").is_none() && plugin_field("plugin:a/").is_none() && plugin_field("rating").is_none());
    }

    /// G19: a plug-in number field compares as a number (`10` > `9`, which as text it isn't), its
    /// rules check as numbers, and an absent value matches no comparison.
    #[test]
    fn numeric_plugin_fields_compare_as_numbers() {
        set_numeric_plugin_fields(["com.ex.num/rank".to_string()]);
        let cat = Catalog::new();
        let mut ten = photo(1);
        ten.plugin_fields.insert("com.ex.num/rank".into(), json!(10));
        let mut nine = photo(2);
        nine.plugin_fields.insert("com.ex.num/rank".into(), json!(9.5));
        let bare = photo(3);
        let field = plugin_field_id("com.ex.num", "rank");
        assert_eq!(field_kind(&field), Some(Kind::Number));
        let r = |op: &str, v: serde_json::Value| rs(json!({"rules": [{"field": field, "op": op, "value": v}]}));
        assert!(r("gt", json!(9.75)).matches(&ten, &cat) && !r("gt", json!(9.75)).matches(&nine, &cat));
        assert!(r("gte", json!("10")).matches(&ten, &cat), "a number written as text");
        assert!(r("between", json!([9, 9.6])).matches(&nine, &cat) && !r("between", json!([9, 9.6])).matches(&ten, &cat));
        assert!(r("is", json!(10)).matches(&ten, &cat) && r("isNot", json!(10)).matches(&nine, &cat));
        assert!(!r("lt", json!(100)).matches(&bare, &cat) && r("isNot", json!(1)).matches(&bare, &cat));
        assert!(r("lt", json!(5)).check(&cat).is_empty());
        assert!(!r("lt", json!("many")).check(&cat).is_empty(), "needs a number");
        // a rule saved with a text operator before still matches the text
        assert!(r("contains", json!("10")).matches(&ten, &cat));
        // other plug-in fields stay text
        assert_eq!(field_kind("plugin:com.ex.num/name"), Some(Kind::Text));
    }

    #[test]
    fn problems_and_description() {
        let r = rs(json!({"rules": [{"field": "rating", "op": "contains", "value": 1}, {"group": {"rules": [{"field": "nope", "op": "is"}]}}]}));
        let messages: Vec<String> = r.check(&Catalog::new()).into_iter().map(|p| p.message).collect();
        assert_eq!(messages, vec!["`rating` has no operator `contains`".to_string(), "unknown field `nope`".to_string()]);
        let r = rs(
            json!({"match": "any", "rules": [{"field": "rating", "op": "gte", "value": 3}, {"field": "captureDate", "op": "inLast", "value": {"n": 2, "unit": "weeks"}}]}),
        );
        assert_eq!(r.describe(), "rating is ≥ 3 or capture date is in the last 2 weeks");
        // every field has a kind with operators
        for (f, _, k) in FIELDS {
            assert!(!ops_for(*k).is_empty(), "{f}");
        }
    }

    /// Keyword Count: a photo with 2 keywords is in "≥ 2", "≤ 2" and "is 2"; a hierarchical path
    /// (travel|italy|rome) is one keyword, and the same keyword twice in different case is one.
    #[test]
    fn keyword_count_rules() {
        let cat = Catalog::new();
        let mut p = photo(1); // travel|italy|rome, food
        let m = |p: &Photo, op: &str, value: serde_json::Value| {
            rs(json!({"rules": [{"field": "keywordCount", "op": op, "value": value}]})).matches(p, &cat)
        };
        assert!(m(&p, "gte", json!(2)) && m(&p, "lte", json!(2)) && m(&p, "is", json!(2)));
        assert!(!m(&p, "gte", json!(3)) && !m(&p, "lt", json!(2)) && m(&p, "between", json!([1, 2])));
        p.meta.keywords.push("Food".into());
        assert!(m(&p, "is", json!(2)), "Food and food are one keyword");
        p.meta.keywords.clear();
        assert!(m(&p, "is", json!(0)) && m(&p, "lte", json!(2)));
        assert_eq!(field_group("keywordCount"), Some("Keywords & People"));
    }

    /// People: the names on face regions. "People contains ana" finds Ana Lima; pets and unnamed
    /// faces are not people; People Count counts each person once.
    #[test]
    fn people_rules() {
        use lcc_meta::{Rect, Region, RegionKind};
        let cat = Catalog::new();
        let region = |name: Option<&str>, kind: RegionKind| Region {
            rect: Rect { x0: 0.4, y0: 0.4, x1: 0.6, y1: 0.6 },
            kind,
            name: name.map(str::to_string),
            description: None,
        };
        let mut p = photo(1);
        let m = |p: &Photo, field: &str, op: &str, value: serde_json::Value| {
            rs(json!({"rules": [{"field": field, "op": op, "value": value}]})).matches(p, &cat)
        };
        assert!(m(&p, "person", "isEmpty", json!(null)) && m(&p, "personCount", "is", json!(0)) && m(&p, "faceCount", "is", json!(0)));
        p.meta.regions = vec![
            region(Some("Ana Lima"), RegionKind::Face),
            region(Some(" ana lima "), RegionKind::Face),
            region(Some("Rex"), RegionKind::Pet),
            region(None, RegionKind::Face),
            region(Some("Bo"), RegionKind::Face),
        ];
        assert!(m(&p, "person", "contains", json!("ana")));
        assert!(m(&p, "person", "is", json!("ANA LIMA")));
        assert!(!m(&p, "person", "is", json!("rex")), "a pet isn't a person");
        assert!(m(&p, "person", "notContains", json!("rex")));
        assert!(m(&p, "person", "isNotEmpty", json!(null)));
        assert!(m(&p, "personCount", "is", json!(2)), "Ana Lima once, Bo; not the pet or the unnamed face");
        assert!(m(&p, "faceCount", "is", json!(4)), "4 face regions: Ana Lima twice, unnamed face, Bo; not the pet");
        assert!(m(&p, "faceCount", "gte", json!(3)));
        assert_eq!(field_group("person"), Some("Keywords & People"));
        assert_eq!(field_group("faceCount"), Some("Keywords & People"));
    }

    /// A shutter-speed rule matches the value the photo shows, not the exact time kept for export (upstream #1692).
    #[test]
    fn shutter_speed_rules_match_the_shown_value() {
        let cat = Catalog::new();
        let mut p = photo(1);
        let m = |p: &Photo, op: &str, value: serde_json::Value| {
            rs(json!({"rules": [{"field": "shutterSpeed", "op": op, "value": value}]})).matches(p, &cat)
        };
        p.meta.exposure_time = Some(1.0 / 2.8);
        p.meta.shutter = "0.3571".into();
        assert!(m(&p, "is", json!("0.3571")) && !m(&p, "isNot", json!("0.3571")), "1/2.8 s is the 0.3571 it shows");
        assert!(m(&p, "lte", json!("0.3571")) && m(&p, "gte", json!("0.3571")));
        p.meta.exposure_time = Some(3333.0 / 10000.0);
        p.meta.shutter = "1/3".into();
        assert!(m(&p, "is", json!("1/3")) && !m(&p, "isNot", json!("1/3")), "3333/10000 s is the 1/3 it shows");
        assert!(m(&p, "gte", json!("1/3")) && m(&p, "lte", json!("1/3")) && !m(&p, "lt", json!("1/3")));
    }

    /// Shutter Speed compares exposure times in seconds, written as the camera shows them: a
    /// photo at 1/250 is in "≤ 1/60" (faster) and not in "≥ 1/60"; "between 1/1000 and 1/125".
    #[test]
    fn shutter_speed_rules() {
        let cat = Catalog::new();
        let mut p = photo(1);
        let m = |p: &Photo, op: &str, value: serde_json::Value| {
            rs(json!({"rules": [{"field": "shutterSpeed", "op": op, "value": value}]})).matches(p, &cat)
        };
        assert!(!m(&p, "gte", json!(0)), "no shutter speed recorded");
        p.meta.shutter = "1/250".into();
        assert!(m(&p, "is", json!("1/250")) && m(&p, "lte", json!("1/60")) && !m(&p, "gte", json!("1/60")));
        assert!(m(&p, "between", json!(["1/1000", "1/125"])) && m(&p, "lt", json!(0.01)));
        assert!(!m(&p, "is", json!("1/0")) && !m(&p, "is", json!("fast")), "a value that isn't a time matches nothing");
        p.meta.shutter = "2\"".into();
        assert!(m(&p, "gte", json!("1")) && m(&p, "is", json!(2)));
        assert_eq!(field_group("shutterSpeed"), Some("Camera Info"));
    }

    /// The Develop state fields: each matches a photo with the setting and not one without.
    #[test]
    fn develop_state_fields() {
        use crate::HistoryStep;
        use std::sync::Arc;
        let cat = Catalog::new();
        let one =
            |p: &Photo, field: &str, value: serde_json::Value| rs(json!({"rules": [{"field": field, "op": "is", "value": value}]})).matches(p, &cat);
        let yes_no = |field: &str, set: &dyn Fn(&mut lcc_develop::DevelopSettings)| {
            let plain = photo(1);
            let mut with = photo(2);
            set(Arc::make_mut(&mut with.develop));
            assert!(!one(&plain, field, json!(true)) && one(&plain, field, json!(false)), "{field}: a photo without the setting");
            assert!(one(&with, field, json!(true)) && !one(&with, field, json!(false)), "{field}: a photo with the setting");
        };
        yes_no("lensCorrections", &|d| d.optics.lens_profile = true);
        yes_no("removeCa", &|d| d.optics.remove_ca = true);
        yes_no("hasPointColor", &|d| d.point_colors.push(lcc_develop::PointColor::default()));
        yes_no("hdrEdit", &|d| d.hdr.enabled = true);

        // Has Adjustments counts what a default preset gave the photo at import; Has Edits does not
        let mut p = photo(3);
        assert!(!one(&p, "hasAdjustments", json!(true)) && one(&p, "hasAdjustments", json!(false)));
        let mut look = p.camera_defaults();
        look.light.exposure = 1.0;
        p.import_look = Some(Arc::new(look.clone()));
        p.develop = Arc::new(look);
        assert!(one(&p, "hasAdjustments", json!(true)), "the import look differs from the camera defaults");
        assert!(one(&p, "edited", json!(false)), "but it is still as imported");
        Arc::make_mut(&mut p.develop).light.exposure = 2.0;
        assert!(one(&p, "edited", json!(true)) && one(&p, "hasAdjustments", json!(true)));

        // Develop Preset reads the history's `Preset: <name>` steps
        let step = |label: &str| HistoryStep { label: label.into(), settings: Arc::new(Default::default()), batch: None };
        let mut p = photo(4);
        let state = |p: &Photo, want: &str| one(p, "developPreset", json!(want));
        assert!(state(&p, "default") && !state(&p, "specified") && !state(&p, "custom"));
        p.history.push(step("Exposure"));
        assert!(state(&p, "default"), "an edit is not a preset");
        p.history.push(step("Preset: Warm Glow"));
        assert!(state(&p, "specified") && !state(&p, "default") && !state(&p, "custom"));
        p.history.push(step("Exposure"));
        assert!(state(&p, "custom") && !state(&p, "specified"));
        p.history.push(step("Preset: Cool"));
        assert!(state(&p, "specified"), "a later preset is the latest change");
        p.history.clear();
        p.history.push(step("Preset: "));
        assert!(state(&p, "default"), "an unnamed step is no preset");
        assert_eq!(field_group("developPreset"), Some("Develop"));
    }

    /// Has AI, Has Generative AI, AI Edit, Masking and Manual Remove: each matches a photo with the edit and not one
    /// without, and AI Edit and the other choices match by membership.
    #[test]
    fn ai_edit_mask_and_retouch_fields() {
        use lcc_develop::{GenFill, Mask, MaskComponent, MaskShape, Spot, SpotMode};
        use std::sync::Arc;
        let cat = Catalog::new();
        let one = |p: &Photo, field: &str, op: &str, value: serde_json::Value| {
            rs(json!({"rules": [{"field": field, "op": op, "value": value}]})).matches(p, &cat)
        };
        let with = |set: &dyn Fn(&mut lcc_develop::DevelopSettings)| {
            let mut p = photo(1);
            set(Arc::make_mut(&mut p.develop));
            p
        };
        let denoised = with(&|d| d.enhance.denoise_on = Some(true));
        let generative = with(&|d| {
            d.spots.push(Spot { mode: SpotMode::Generate, generated: Some(GenFill::default()), ..Spot::default() });
        });
        let marked_only = with(&|d| d.spots.push(Spot { mode: SpotMode::Generate, ..Spot::default() }));
        let plain = photo(2);

        // Has AI: any edit Cf records on the photo
        for (p, want) in [(&plain, false), (&denoised, true), (&generative, true), (&marked_only, false)] {
            assert_eq!(one(p, "hasAi", "is", json!(true)), want);
            assert_eq!(one(p, "hasAi", "is", json!(false)), !want);
        }
        // Has Generative AI: only the fill
        assert!(one(&generative, "hasGenAi", "is", json!(true)) && !one(&denoised, "hasGenAi", "is", json!(true)));
        assert!(one(&denoised, "hasGenAi", "is", json!(false)) && !one(&plain, "hasGenAi", "is", json!(true)));

        // AI Edit: the chosen edit among the applied ones; `none` is no edit
        let both = with(&|d| {
            d.enhance.denoise_on = Some(true);
            d.spots.push(Spot { mode: SpotMode::Generate, generated: Some(GenFill::default()), ..Spot::default() });
        });
        assert!(one(&both, "aiEdit", "is", json!("denoise")) && one(&both, "aiEdit", "is", json!("generativeFill")));
        assert!(!one(&both, "aiEdit", "is", json!("none")) && one(&both, "aiEdit", "isNot", json!("none")));
        assert!(one(&denoised, "aiEdit", "is", json!("denoise")) && !one(&denoised, "aiEdit", "is", json!("generativeFill")));
        assert!(one(&plain, "aiEdit", "is", json!("none")) && !one(&plain, "aiEdit", "is", json!("denoise")));
        assert!(one(&plain, "aiEdit", "isNot", json!("denoise")) && !one(&denoised, "aiEdit", "isNot", json!("denoise")));

        // Masking: the mask types it has
        let mask = |shape: MaskShape| Mask {
            components: vec![MaskComponent { name: None, anchor: None, op: Default::default(), invert: false, shape }],
            ..Mask::default()
        };
        let masked = with(&|d| {
            d.masks.push(mask(MaskShape::Sky));
            d.masks.push(mask(MaskShape::Linear { start: Default::default(), end: Default::default() }));
        });
        assert!(one(&masked, "maskType", "is", json!("sky")) && one(&masked, "maskType", "is", json!("linear")));
        assert!(!one(&masked, "maskType", "is", json!("subject")) && one(&masked, "maskType", "isNot", json!("subject")));
        assert!(!one(&masked, "maskType", "is", json!("none")) && one(&plain, "maskType", "is", json!("none")));

        // Manual Remove: the modes of its spots
        let healed = with(&|d| {
            d.spots.push(Spot { mode: SpotMode::Heal, ..Spot::default() });
            d.spots.push(Spot { mode: SpotMode::Clone, ..Spot::default() });
        });
        assert!(one(&healed, "manualRemove", "is", json!("heal")) && one(&healed, "manualRemove", "is", json!("clone")));
        assert!(!one(&healed, "manualRemove", "is", json!("remove")) && one(&healed, "manualRemove", "isNot", json!("remove")));
        assert!(one(&plain, "manualRemove", "is", json!("none")) && !one(&healed, "manualRemove", "is", json!("none")));
        assert!(one(&marked_only, "manualRemove", "is", json!("generate")));

        for f in ["hasAi", "hasGenAi", "aiEdit", "maskType", "manualRemove"] {
            assert_eq!(field_group(f), Some("Develop"), "{f}");
        }
    }

    /// Published Via and Publish Collection read the photo's publish links: the service's name as the engine last
    /// gave it, the collection's own name. A photo with no link is empty, an unknown name matches nothing, and a
    /// number or a date is a problem, not a panic.
    #[test]
    fn publish_fields_follow_the_links() {
        use crate::remote::{PUBLISH_SERVICE, RemoteIdentity, SyncState};
        use crate::{Album, AlbumId, Op};
        let mut cat = Catalog::new();
        let (a, b) = (photo(1), photo(2));
        cat.apply(Op::AddPhoto { photo: Box::new(a.clone()) }).unwrap();
        cat.apply(Op::AddPhoto { photo: Box::new(b.clone()) }).unwrap();
        cat.apply(Op::AddAlbum { album: Album::new(AlbumId(7), "Web") }).unwrap();
        let link = RemoteIdentity {
            photo_id: a.id,
            service: PUBLISH_SERVICE.into(),
            account_id: "svc-1/7".into(),
            remote_id: "a.jpg".into(),
            remote_checksum: None,
            remote_updated_at: None,
            last_synced_at: None,
            sync_state: SyncState::Synced,
        };
        cat.apply(Op::SetRemote { photo: a.id, service: link.service.clone(), account_id: link.account_id.clone(), record: Some(Box::new(link)) })
            .unwrap();
        let one = |cat: &Catalog, p: &Photo, field: &str, op: &str, value: serde_json::Value| {
            rs(json!({"rules": [{"field": field, "op": op, "value": value}]})).matches(p, cat)
        };
        // the service has no name until the engine gives one
        assert!(!one(&cat, &a, "publishedVia", "contains", json!("disk")));
        cat.set_publish_services([("svc-1".to_string(), "Hard Disk".to_string())].into_iter().collect());
        assert!(one(&cat, &a, "publishedVia", "is", json!("hard disk")) && one(&cat, &a, "publishedVia", "contains", json!("disk")));
        assert!(!one(&cat, &b, "publishedVia", "contains", json!("disk")), "no link, no match");
        assert!(one(&cat, &b, "publishedVia", "isEmpty", json!(null)) && one(&cat, &a, "publishedVia", "isNotEmpty", json!(null)));
        assert!(one(&cat, &b, "publishedVia", "isNot", json!("Hard Disk")) && !one(&cat, &a, "publishedVia", "isNot", json!("Hard Disk")));
        assert!(!one(&cat, &a, "publishedVia", "is", json!("Nowhere")));
        assert!(one(&cat, &a, "publishCollection", "is", json!("Web")) && !one(&cat, &b, "publishCollection", "is", json!("Web")));
        assert!(one(&cat, &a, "publishCollection", "notContains", json!("print")));
        // a collection that is gone, or a link whose account isn't ours to read, has no name
        cat.apply(Op::RemoveAlbum { id: AlbumId(7) }).unwrap();
        assert!(!one(&cat, &a, "publishCollection", "is", json!("Web")));
        assert!(one(&cat, &a, "publishCollection", "isEmpty", json!(null)));
        // bad rules are problems
        for (field, op, value) in [("publishedVia", "gte", json!(3)), ("publishedVia", "contains", json!(""))] {
            let r = rs(json!({"rules": [{"field": field, "op": op, "value": value}]}));
            assert!(!r.check(&cat).is_empty(), "{field} {op} {value}");
            assert!(!r.matches(&a, &cat) || op == "contains", "{field} {op} {value}");
        }
    }

    /// A smart album's cached count follows the publish rules: a link set or removed is followed from the photo, a
    /// service named, renamed or dropped makes the counts be taken again, and an orphan link (its service gone from
    /// publish.json) matches nothing.
    #[test]
    fn publish_rules_keep_the_counts_current() {
        use crate::remote::{PUBLISH_SERVICE, RemoteIdentity, SyncState};
        use crate::tally::AlbumTally;
        use crate::{Album, AlbumId, Op};
        let mut cat = Catalog::new();
        let a = photo(1);
        cat.apply(Op::AddPhoto { photo: Box::new(a.clone()) }).unwrap();
        cat.apply(Op::AddAlbum { album: Album { smart: Some(Box::default()), ..Album::new(AlbumId(5), "Via disk") } }).unwrap();
        let rules = rs(json!({"rules": [{"field": "publishedVia", "op": "is", "value": "Disk"}]}));
        let filter = crate::Filter { rule_set: Some(rules), ..Default::default() };
        cat.apply(Op::SetAlbumRules { id: AlbumId(5), rules: Box::new(filter) }).unwrap();
        let count = |t: &AlbumTally| t.counts().get(&AlbumId(5)).copied();
        let mut tally = AlbumTally::of(&cat);
        assert_eq!(count(&tally), Some(0));
        let link = RemoteIdentity {
            photo_id: a.id,
            service: PUBLISH_SERVICE.into(),
            account_id: "svc-1/9".into(),
            remote_id: "a.jpg".into(),
            remote_checksum: None,
            remote_updated_at: None,
            last_synced_at: None,
            sync_state: SyncState::Synced,
        };
        // a link alone, with no name for its service: nothing matches
        cat.apply(Op::SetRemote {
            photo: a.id,
            service: link.service.clone(),
            account_id: link.account_id.clone(),
            record: Some(Box::new(link.clone())),
        })
        .unwrap();
        if !tally.update(&cat) {
            tally = AlbumTally::of(&cat);
        }
        assert_eq!(count(&tally), Some(0), "an orphan link matches nothing");
        // naming the service changes the counts without a photo being touched
        cat.set_publish_services([("svc-1".to_string(), "Disk".to_string())].into_iter().collect());
        assert!(!tally.update(&cat), "the counts are taken again");
        tally = AlbumTally::of(&cat);
        assert_eq!(count(&tally), Some(1));
        // the service goes: so does the match
        cat.set_publish_services(Default::default());
        assert!(!tally.update(&cat));
        assert_eq!(count(&AlbumTally::of(&cat)), Some(0));
        // a link removed is followed from the photo
        cat.set_publish_services([("svc-1".to_string(), "Disk".to_string())].into_iter().collect());
        tally = AlbumTally::of(&cat);
        cat.apply(Op::SetRemote { photo: a.id, service: link.service, account_id: link.account_id, record: None }).unwrap();
        assert!(tally.update(&cat), "a link change is followed");
        assert_eq!(count(&tally), Some(0));
    }

    /// The status and metadata fields (Has Snapshots, Has Smart Preview, Label Text, Extended Description, Any
    /// Searchable IPTC / EXIF, Last Exported).
    #[test]
    fn status_and_metadata_fields() {
        let mut cat = Catalog::new();
        let mut p = photo(1);
        p.label = None;
        let one = |cat: &Catalog, p: &Photo, field: &str, op: &str, value: serde_json::Value| {
            rs(json!({"rules": [{"field": field, "op": op, "value": value}]})).matches(p, cat)
        };
        // Has Snapshots counts the versions a person saved, not the ones Cf made by itself
        let version = |auto| crate::Version { name: "v".into(), created: "2026-11-01T10:00:00".into(), settings: Default::default(), auto };
        assert!(one(&cat, &p, "hasSnapshots", "is", json!(false)) && !one(&cat, &p, "hasSnapshots", "is", json!(true)));
        p.versions.push(version(true));
        assert!(!one(&cat, &p, "hasSnapshots", "is", json!(true)), "an automatic version is no snapshot");
        p.versions.push(version(false));
        assert!(one(&cat, &p, "hasSnapshots", "is", json!(true)) && !one(&cat, &p, "hasSnapshots", "is", json!(false)));
        // Has Smart Preview follows what the engine last listed
        assert!(one(&cat, &p, "smartPreview", "is", json!(false)), "nothing listed yet");
        cat.set_smart_previews([p.id].into_iter().collect());
        assert!(one(&cat, &p, "smartPreview", "is", json!(true)) && !one(&cat, &p, "smartPreview", "is", json!(false)));
        assert!(!one(&cat, &photo(2), "smartPreview", "is", json!(true)), "only the listed photos");
        // Label Text is the standard name, whatever the label was renamed to; empty with no label
        assert!(one(&cat, &p, "labelText", "isEmpty", json!(null)));
        p.label = Some(crate::ColorLabel::Red);
        cat.apply(crate::Op::SetLabelName { label: crate::ColorLabel::Red, name: Some("Hero".into()) }).unwrap();
        assert!(one(&cat, &p, "labelText", "is", json!("Red")) && !one(&cat, &p, "labelText", "is", json!("Hero")));
        assert!(one(&cat, &p, "labelText", "isNotEmpty", json!(null)) && one(&cat, &p, "labelText", "isNot", json!("Blue")));
        // Extended Description, and the searches over the IPTC and the EXIF fields
        p.meta.extended_description = "A long walk at dusk".into();
        p.meta.camera = "Canon EOS R8".into();
        p.meta.caption = "Sunset over the bay".into();
        assert!(one(&cat, &p, "extendedDescription", "contains", json!("dusk")));
        assert!(one(&cat, &p, "iptcText", "contains", json!("sunset")) && !one(&cat, &p, "iptcText", "contains", json!("canon")));
        assert!(one(&cat, &p, "exifText", "contains", json!("canon eos")) && !one(&cat, &p, "exifText", "contains", json!("sunset")));
        // Last Exported matches by date, and a photo never exported (or reset) matches no date rule
        let at = |p: &Photo, op: &str, value: serde_json::Value| one(&cat, p, "lastExported", op, value);
        for (op, value) in
            [("is", json!("2026-11-10")), ("inLast", json!(1)), ("notInLast", json!(1)), ("before", json!("2030-01-01")), ("today", json!(null))]
        {
            assert!(!at(&p, op, value.clone()), "never exported: {op}");
        }
        assert!(at(&p, "isEmpty", json!(null)));
        p.exported = Some("2026-11-10T08:00:00".into());
        assert!(at(&p, "is", json!("2026-11-10")) && at(&p, "after", json!("2026-11-01")) && at(&p, "before", json!("2026-12-01")));
        assert!(at(&p, "between", json!(["2026-11-01", "2026-11-30"])) && !at(&p, "after", json!("2026-11-10")) && !at(&p, "isEmpty", json!(null)));
        assert_eq!(field_group("lastExported"), Some("Date"));
        assert_eq!(field_group("hasSnapshots"), Some("Develop"));
    }

    #[test]
    fn shutter_seconds_parses_camera_notation() {
        for (s, want) in [("1/250", Some(0.004)), (" 1/250 s", Some(0.004)), ("0.5", Some(0.5)), ("2\"", Some(2.0)), ("30s", Some(30.0))] {
            assert_eq!(crate::parse_shutter_seconds(s), want, "{s}");
        }
        // the same times as the app displays them (including the ″ of a whole second): the ingest string
        // has to read back as the time it came from (issue #1619)
        for (s, want) in [
            ("1/250", Some(0.004)),
            ("0.4", Some(0.4)),
            ("0.8", Some(0.8)),
            ("1\u{2033}", Some(1.0)),
            ("1.3\u{2033}", Some(1.3)),
            ("2.5\u{2033}", Some(2.5)),
            ("30\u{2033}", Some(30.0)),
        ] {
            assert_eq!(crate::parse_shutter_seconds(s), want, "{s}");
        }
        for s in ["", "1/0", "0", "-1/250", "-1/-250", "1/-250", "0/250", "fast", "inf", "NaN", "1/x"] {
            assert_eq!(crate::parse_shutter_seconds(s), None, "{s}");
        }
    }

    /// File Extension ignores case and a leading dot; Copy Name, Alt Text, City, State /
    /// Province and Country are text fields of their own (Location still matches all of them).
    #[test]
    fn file_source_description_and_location_rules() {
        let cat = Catalog::new();
        let mut p = photo(1); // IMG_0042.CR2
        let m = |p: &Photo, field: &str, op: &str, value: serde_json::Value| {
            rs(json!({"rules": [{"field": field, "op": op, "value": value}]})).matches(p, &cat)
        };
        assert!(m(&p, "extension", "is", json!("cr2")) && m(&p, "extension", "is", json!(".CR2")));
        assert!(!m(&p, "extension", "is", json!("jpg")));
        p.file_name = "README".into();
        assert!(m(&p, "extension", "isEmpty", json!(null)), "no dot, no extension");
        p.file_name = "archive.tar.gz".into();
        assert!(m(&p, "extension", "is", json!("gz")));
        p.file_name = ".hidden".into();
        assert!(m(&p, "extension", "isEmpty", json!(null)), "a dot file has no extension");
        assert!(m(&p, "copyName", "isEmpty", json!(null)));
        p.copy_name = Some("Black and white".into());
        assert!(m(&p, "copyName", "contains", json!("black")));
        p.meta.alt_text = "A red kite over a hill".into();
        assert!(m(&p, "altText", "contains", json!("kite")));
        p.meta.city = "Porto".into();
        p.meta.state = "Porto District".into();
        p.meta.country = "Portugal".into();
        assert!(m(&p, "city", "is", json!("porto")) && m(&p, "state", "startsWith", json!("porto")) && m(&p, "country", "is", json!("portugal")));
        assert!(!m(&p, "city", "is", json!("portugal")), "City tests only the city");
        assert!(m(&p, "location", "contains", json!("portugal")), "Location still covers the country");
    }

    /// Same Content as Another Photo: another photo of the library has the same file content, under another name
    /// or in another folder (a Duplicate's `:dup` key included).
    /// * A virtual copy is the same photo, not another one: it never matches and never makes a match.
    /// * Neither does a photo in Recently Deleted or one only browsed in Local, nor a photo with no content hash.
    /// * It follows the library: a twin deleted, restored, removed or given other content changes the others.
    #[test]
    fn same_content_as_another_photo() {
        use crate::Op;
        let mut cat = Catalog::new();
        let with = |id: u64, hash: Option<&str>| {
            let mut p = photo(id);
            p.content_hash = hash.map(str::to_string);
            p
        };
        let mut v = with(5, Some("cc"));
        v.copy_of = Some(PhotoId(4));
        let mut local = with(7, Some("dd"));
        local.local = true;
        for p in [with(1, Some("aa")), with(2, Some("aa:dup2")), with(3, None), with(4, Some("cc")), v, with(6, Some("dd")), local, with(8, None)] {
            cat.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        let same = |cat: &Catalog| -> Vec<u64> {
            let r = rs(json!({"rules": [{"field": "sameContent", "op": "is", "value": true}]}));
            let not = rs(json!({"rules": [{"field": "sameContent", "op": "is", "value": false}]}));
            let mut ids: Vec<u64> = cat.photos().filter(|p| r.matches(p, cat)).map(|p| p.id.0).collect();
            ids.sort_unstable();
            assert!(cat.photos().all(|p| r.matches(p, cat) != not.matches(p, cat)), "is no is the opposite");
            ids
        };
        assert_eq!(same(&cat), vec![1, 2], "a Duplicate's key is the same content; a virtual copy and a Local photo don't count");
        // the twin goes to Recently Deleted: the other is alone, and counts as touched (album counts and views
        // follow an edit through the photos it touched); restored, both again
        let before = cat.revision;
        cat.apply(Op::SetDeleted { id: PhotoId(2), deleted: true }).unwrap();
        assert_eq!(same(&cat), Vec::<u64>::new());
        assert_eq!(cat.touched_since(before), Some(vec![PhotoId(1), PhotoId(2)]));
        cat.apply(Op::SetDeleted { id: PhotoId(2), deleted: false }).unwrap();
        assert_eq!(same(&cat), vec![1, 2]);
        // a batch that fails midway is undone as a whole: nothing changed
        let bad = Op::Batch { ops: vec![Op::SetDeleted { id: PhotoId(2), deleted: true }, Op::SetRating { id: PhotoId(2), rating: 9 }] };
        assert!(cat.apply(bad).is_err());
        assert_eq!(same(&cat), vec![1, 2]);
        // a copy of the catalog (made to count in the background) knows nothing yet, and while no smart album asks
        // its edits follow no contents; once one asks, they touch the twins, so counts made before them can follow
        let mut copy = cat.clone();
        copy.apply(Op::SetDeleted { id: PhotoId(3), deleted: true }).unwrap();
        let mut album = crate::Album::new(crate::AlbumId(1), "Twins");
        album.smart = Some(Box::new(crate::Filter {
            rule_set: Some(rs(json!({"rules": [{"field": "sameContent", "op": "is", "value": true}]}))),
            ..Default::default()
        }));
        copy.apply(Op::AddAlbum { album }).unwrap();
        let before = copy.revision;
        copy.apply(Op::SetDeleted { id: PhotoId(2), deleted: true }).unwrap();
        assert_eq!(copy.touched_since(before), Some(vec![PhotoId(1), PhotoId(2)]));
        // the Local photo is imported for real
        cat.apply(Op::SetLocal { id: PhotoId(7), local: false }).unwrap();
        assert_eq!(same(&cat), vec![1, 2, 6, 7]);
        // a file's content changed (Reload): it leaves one pair and joins another
        let p = cat.photo(PhotoId(1)).unwrap().clone();
        let set = |hash: &str| Op::SetContent {
            id: PhotoId(1),
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: Some(hash.into()),
            preview_only: None,
            preview_checked: String::new(),
        };
        cat.apply(set("dd")).unwrap();
        assert_eq!(same(&cat), vec![1, 6, 7]);
        // gone for good
        cat.apply(Op::RemovePhoto { id: PhotoId(6) }).unwrap();
        assert_eq!(same(&cat), vec![1, 7]);
    }

    /// In a Stack, Video Duration (seconds; photos have none), Cropped and Treatment.
    #[test]
    fn source_file_and_develop_rules() {
        use crate::{Op, Stack, StackId};
        let mut cat = Catalog::new();
        let a = photo(1);
        let b = photo(2);
        let c = photo(3);
        for p in [&a, &b, &c] {
            cat.apply(Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
        }
        cat.apply(Op::AddStack { stack: Stack { id: StackId(1), photos: vec![a.id, b.id], collapsed: false } }).unwrap();
        let m = |p: &Photo, field: &str, op: &str, value: serde_json::Value| {
            rs(json!({"rules": [{"field": field, "op": op, "value": value}]})).matches(p, &cat)
        };
        assert!(m(&a, "stacked", "is", json!(true)) && m(&b, "stacked", "is", json!(true)));
        assert!(m(&c, "stacked", "is", json!(false)));
        let mut v = photo(4);
        assert!(!m(&v, "duration", "gte", json!(0)), "a photo has no duration");
        v.duration = Some(95.0);
        assert!(m(&v, "duration", "gt", json!(60)) && m(&v, "duration", "between", json!([90, 120])));
        let mut d = photo(5);
        assert!(m(&d, "cropped", "is", json!(false)) && m(&d, "treatment", "is", json!("color")));
        let mut s = (*d.develop).clone();
        s.crop.geometry.rect = lcc_geom::Rect::new(0.1, 0.0, 0.9, 1.0);
        s.treatment = lcc_develop::Treatment::Bw;
        d.develop = std::sync::Arc::new(s);
        assert!(m(&d, "cropped", "is", json!(true)) && m(&d, "treatment", "is", json!("monochrome")));
        assert!(m(&d, "treatment", "isNot", json!("color")));
        let mut s = (*d.develop).clone();
        s.crop = Default::default();
        s.crop.geometry.angle = 2.0;
        d.develop = std::sync::Arc::new(s);
        assert!(m(&d, "cropped", "is", json!(true)), "straightening counts as a crop");
    }

    /// Size follows the photo as shown: rotated a quarter turn a landscape frame is a portrait, and
    /// a crop changes its edges and its megapixels. Long / Short Edge are in pixels.
    #[test]
    fn size_rules_follow_orientation_and_crop() {
        let cat = Catalog::new();
        let mut p = photo(1); // 6000 × 4000
        let m = |p: &Photo, field: &str, op: &str, value: serde_json::Value| {
            rs(json!({"rules": [{"field": field, "op": op, "value": value}]})).matches(p, &cat)
        };
        assert!(m(&p, "aspect", "is", json!("landscape")) && m(&p, "longEdge", "is", json!(6000)) && m(&p, "shortEdge", "is", json!(4000)));
        assert!(m(&p, "megapixels", "is", json!(24)));
        let mut s = (*p.develop).clone();
        s.orientation = lcc_geom::Orientation::Rotate90;
        p.develop = std::sync::Arc::new(s.clone());
        assert!(m(&p, "aspect", "is", json!("portrait")) && m(&p, "longEdge", "is", json!(6000)));
        // a square crop of the rotated frame: 4000 wide, 4000 of its 6000 tall
        s.crop.geometry.rect = lcc_geom::Rect::new(0.0, 1.0 / 6.0, 1.0, 5.0 / 6.0);
        p.develop = std::sync::Arc::new(s);
        assert!(m(&p, "aspect", "is", json!("square")) && m(&p, "longEdge", "is", json!(4000)));
        assert!(m(&p, "megapixels", "is", json!(16)), "a 4000 × 4000 crop is 16 MP, not the sensor's 24");
        assert!(m(&p, "megapixels", "lt", json!(20)) && !m(&p, "megapixels", "gte", json!(24)));
        assert!(m(&p, "aspect", "isNot", json!("portrait")));
        let empty = Photo::new(PhotoId(9), Source::Demo { scene: 0 }, "x.jpg", "JPEG", 0, 0, "2026-09-20T10:00:00");
        assert!(
            !m(&empty, "aspect", "is", json!("landscape")) && !m(&empty, "aspect", "is", json!("square")) && m(&empty, "longEdge", "is", json!(0))
        );
        assert!(m(&empty, "megapixels", "is", json!(0)));
    }

    /// Bits Per Channel, Source Color Mode and Source Color Profile read what the source file's header said; a photo
    /// not read yet matches none of them, and a file with no profile is Lightroom's `Untagged`.
    #[test]
    fn source_colour_fields_follow_what_the_file_said() {
        use lcc_meta::{ColourModel, SourceColour};
        let cat = Catalog::new();
        let mut p = photo(1);
        let m = |p: &Photo, field: &str, op: &str, value: serde_json::Value| {
            rs(json!({"rules": [{"field": field, "op": op, "value": value}]})).matches(p, &cat)
        };
        for (field, op, value) in [
            ("bitsPerChannel", "is", json!(8)),
            ("sourceColorMode", "is", json!("rgb")),
            ("sourceColorMode", "isNot", json!("rgb")),
            ("sourceColorProfile", "contains", json!("srgb")),
            ("sourceColorProfile", "is", json!("Untagged")),
        ] {
            assert!(!m(&p, field, op, value), "{field} {op}: a photo not read yet matches no colour rule");
        }
        p.meta.source_colour = Some(SourceColour { bits: 16, model: ColourModel::Rgb, profile: "Display P3".into(), version: 1 });
        assert!(m(&p, "bitsPerChannel", "is", json!(16)) && !m(&p, "bitsPerChannel", "is", json!(8)) && m(&p, "bitsPerChannel", "gte", json!(10)));
        assert!(
            m(&p, "sourceColorMode", "is", json!("rgb"))
                && m(&p, "sourceColorMode", "isNot", json!("raw"))
                && !m(&p, "sourceColorMode", "is", json!("raw"))
        );
        assert!(m(&p, "sourceColorProfile", "is", json!("display p3")) && m(&p, "sourceColorProfile", "contains", json!("P3")));
        assert!(!m(&p, "sourceColorProfile", "is", json!("Untagged")));
        p.meta.source_colour = Some(SourceColour { bits: 14, model: ColourModel::Raw, profile: String::new(), version: 1 });
        assert!(m(&p, "sourceColorProfile", "is", json!("Untagged")) && !m(&p, "sourceColorProfile", "isEmpty", json!("")));
        assert!(m(&p, "sourceColorMode", "is", json!("raw")) && m(&p, "bitsPerChannel", "is", json!(14)));
        p.meta.source_colour = Some(SourceColour::nothing_found());
        assert!(!m(&p, "bitsPerChannel", "is", json!(0)), "a file that says nothing has no depth");
        assert!(m(&p, "sourceColorMode", "is", json!("other")));
    }

    /// Width and Height are the shown frame, like the edges; the uncropped fields are the whole frame
    /// (turned by the orientation, never cut by the crop).
    #[test]
    fn width_and_height_follow_the_crop_and_the_uncropped_fields_do_not() {
        let cat = Catalog::new();
        let mut p = photo(1); // 6000 × 4000
        let m = |p: &Photo, field: &str, op: &str, value: serde_json::Value| {
            rs(json!({"rules": [{"field": field, "op": op, "value": value}]})).matches(p, &cat)
        };
        assert!(m(&p, "width", "is", json!(6000)) && m(&p, "height", "is", json!(4000)));
        assert!(m(&p, "widthUncropped", "is", json!(6000)) && m(&p, "heightUncropped", "is", json!(4000)));
        let mut s = (*p.develop).clone();
        s.orientation = lcc_geom::Orientation::Rotate90;
        // a square crop of the rotated frame: 4000 wide, 4000 of its 6000 tall
        s.crop.geometry.rect = lcc_geom::Rect::new(0.0, 1.0 / 6.0, 1.0, 5.0 / 6.0);
        p.develop = std::sync::Arc::new(s);
        assert!(m(&p, "width", "is", json!(4000)) && m(&p, "height", "is", json!(4000)), "the crop, after the turn");
        assert!(!m(&p, "height", "is", json!(6000)));
        assert!(m(&p, "widthUncropped", "is", json!(4000)) && m(&p, "heightUncropped", "is", json!(6000)), "the turn, not the crop");
        assert!(m(&p, "longEdgeUncropped", "is", json!(6000)) && m(&p, "shortEdgeUncropped", "is", json!(4000)));
        assert!(m(&p, "longEdge", "is", json!(4000)), "the cropped edge is the crop's");
        assert!(m(&p, "megapixelsUncropped", "is", json!(24)) && m(&p, "megapixels", "is", json!(16)));
        assert!(m(&p, "megapixelsUncropped", "gte", json!(20)) && !m(&p, "megapixels", "gte", json!(20)));
    }

    /// Any Searchable Text also finds the state / province, the alt text, a person on a face and
    /// a virtual copy's name, as it already finds the city and country.
    #[test]
    fn any_searchable_text_covers_new_fields() {
        let cat = Catalog::new();
        let mut p = photo(1);
        let m = |p: &Photo, value: &str| rs(json!({"rules": [{"field": "text", "op": "contains", "value": value}]})).matches(p, &cat);
        for word in ["oregon", "kite", "ana", "bluish"] {
            assert!(!m(&p, word), "{word}");
        }
        p.meta.state = "Oregon".into();
        p.meta.alt_text = "A kite".into();
        p.meta.regions = vec![lcc_meta::Region {
            rect: lcc_meta::Rect { x0: 0.4, y0: 0.4, x1: 0.6, y1: 0.6 },
            kind: lcc_meta::RegionKind::Face,
            name: Some("Ana".into()),
            description: None,
        }];
        p.copy_name = Some("Bluish".into());
        for word in ["oregon", "kite", "ana", "bluish"] {
            assert!(m(&p, word), "{word}");
        }
    }

    /// Any Searchable Text also finds the headline, the category, the other categories and the
    /// subject codes.
    #[test]
    fn any_searchable_text_covers_iptc_content() {
        let cat = Catalog::new();
        let mut p = photo(1);
        let m = |p: &Photo, value: &str| rs(json!({"rules": [{"field": "text", "op": "contains", "value": value}]})).matches(p, &cat);
        let words = ["flood", "wea", "rain", "rivers", "17000000", "06006000"];
        for word in words {
            assert!(!m(&p, word), "{word}");
        }
        p.meta.headline = "Flood waters rise".into();
        p.meta.category = "WEA".into();
        p.meta.supplemental_categories = vec!["Rain".into(), "Rivers".into()];
        p.meta.subject_code = vec!["17000000".into(), "06006000".into()];
        for word in words {
            assert!(m(&p, word), "{word}");
        }
    }

    /// Missing File (issue #2713): a library photo whose file the engine last found gone, as
    /// listed to the catalog. Unlisted counts as present, a photo with no file (demo, Local
    /// browse, deleted) is never missing, `is no` is the opposite, and the list changing is a
    /// revision the tallies recount from.
    #[test]
    fn missing_file_rules_follow_the_listed_gone_files() {
        use crate::tally::AlbumTally;
        use crate::{Album, AlbumId, Op};
        let mut cat = Catalog::new();
        let mut gone = photo(1);
        gone.source = Source::File { path: "/pics/gone.jpg".into() };
        let mut here = photo(2);
        here.source = Source::File { path: "/pics/here.jpg".into() };
        let mut local = photo(3);
        local.source = Source::File { path: "/pics/local.jpg".into() };
        local.local = true;
        let demo = photo(4);
        for p in [gone.clone(), here.clone(), local.clone(), demo.clone()] {
            cat.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        let yes = rs(json!({"rules": [{"field": "missingFile", "op": "is", "value": true}]}));
        let no = rs(json!({"rules": [{"field": "missingFile", "op": "is", "value": false}]}));
        assert!(yes.check(&cat).is_empty() && no.check(&cat).is_empty(), "a valid rule");
        assert_eq!(field_group("missingFile"), Some("File"));
        let ids = |r: &RuleSet| {
            let mut v: Vec<u64> = cat.photos().filter(|p| r.matches(p, &cat)).map(|p| p.id.0).collect();
            v.sort_unstable();
            v
        };
        assert!(
            ids(&yes).is_empty() && ids(&no) == vec![1, 2, 3, 4],
            "nothing listed: all present, the Local and demo ones included (never missing)"
        );
        // the smart album of missing photos, counted before the list arrives
        cat.apply(Op::AddAlbum {
            album: Album {
                smart: Some(Box::new(crate::Filter { rule_set: Some(yes.clone()), ..Default::default() })),
                ..Album::new(AlbumId(5), "Gone")
            },
        })
        .unwrap();
        let mut tally = AlbumTally::of(&cat);
        assert_eq!(tally.counts().get(&AlbumId(5)), Some(&0));
        // the engine lists the gone file (and tries the Local and demo ones: out of scope)
        cat.set_missing_files([gone.id, local.id, demo.id].into_iter().collect());
        assert!(!tally.update(&cat), "a new list is not followed photo by photo: counted again");
        tally = AlbumTally::of(&cat);
        assert_eq!(ids(&yes), vec![1]);
        assert_eq!(ids(&no), vec![2, 3, 4], "is no is the opposite, the Local and demo photos included");
        assert_eq!(tally.counts().get(&AlbumId(5)), Some(&1), "the smart collection counts the missing photo");
        assert_eq!(yes.describe(), "missing file is yes");
        // the file comes back: the list empties and the album is empty again
        cat.set_missing_files(Default::default());
        assert!(ids(&yes).is_empty());
    }

    /// Yes/no fields read "Yes" / "No", and a value means the same to matching and to every
    /// summary: `false`, `"false"`, `"no"` and `0` are no; `true`, `"yes"`, `1` and a missing value
    /// are yes. Anything else is reported, not silently taken as yes.
    #[test]
    fn yes_no_values() {
        for v in [json!(true), json!("true"), json!("Yes"), json!(1), json!(1.0), json!(null)] {
            assert_eq!(bool_value(&v), Some(true), "{v}");
        }
        for v in [json!(false), json!("false"), json!(" NO "), json!(0), json!(0.0)] {
            assert_eq!(bool_value(&v), Some(false), "{v}");
        }
        for v in [json!("maybe"), json!(2), json!(0.5), json!(-1), json!([true]), json!({"x": 1})] {
            assert_eq!(bool_value(&v), None, "{v}");
        }
        assert_eq!((bool_label(true), bool_label(false)), ("Yes", "No"));
        let cat = Catalog::new();
        let p = photo(1); // unedited
        assert!(rs(json!({"rules": [{"field": "edited", "op": "is", "value": "false"}]})).matches(&p, &cat), "\"false\" means no");
        assert!(
            !rs(json!({"rules": [{"field": "edited", "op": "is", "value": "false"}, {"field": "hasGps", "op": "is", "value": "yes"}]}))
                .matches(&p, &cat)
        );
        assert!(!rs(json!({"rules": [{"field": "edited", "op": "is", "value": "maybe"}]})).matches(&p, &cat), "an unreadable value matches nothing");
        let r = rs(json!({"rules": [{"field": "edited", "op": "is", "value": true}, {"field": "cropped", "op": "is", "value": "false"}]}));
        assert_eq!(r.describe(), "has edits is yes and cropped is no");
        let bad = rs(json!({"rules": [{"field": "edited", "op": "is", "value": "maybe"}]}));
        let messages: Vec<String> = bad.check(&cat).into_iter().map(|p| p.message).collect();
        assert_eq!(messages, vec!["`edited` is yes or no, not \"maybe\"".to_string()]);
    }

    /// "In the last N" never overflows, whatever N an agent or a saved file holds: a zero,
    /// negative or unreadable N matches nothing (either way round); an N beyond 10,000 years means
    /// "ever", so every dated photo is in it and none is outside it.
    #[test]
    fn in_the_last_survives_hostile_counts() {
        set_now(Some("2026-09-01T00:00:00".into()));
        let cat = Catalog::new();
        let p = photo(1); // captured 2026-08-14
        let m = |op: &str, n: serde_json::Value, unit: &str| {
            rs(json!({"rules": [{"field": "captureDate", "op": op, "value": {"n": n, "unit": unit}}]})).matches(&p, &cat)
        };
        for n in [json!(0), json!(-5), json!(-1e30), json!(-9.3e18), json!("soon")] {
            for op in ["inLast", "notInLast"] {
                assert!(!m(op, n.clone(), "years"), "{op} {n}");
            }
        }
        for n in [json!(1e30), json!(9.3e18), json!(u64::MAX), json!(20_000)] {
            assert!(m("inLast", n.clone(), "years"), "{n} years is ever");
            assert!(!m("notInLast", n.clone(), "years"), "{n}");
        }
        assert!(m("inLast", json!(1e30), "hours") && m("inLast", json!(30), "days"));
        set_now(None);
    }

    /// Every rule's value is checked against its field, so a rule that can't mean anything is
    /// reported instead of quietly matching nothing (or everything). Each problem says which rule
    /// it is about: "rule 2", or "rule 2.1" inside a group.
    #[test]
    fn values_are_checked_against_their_field() {
        use crate::{Album, AlbumId, Op};
        let mut cat = Catalog::new();
        cat.apply(Op::AddAlbum { album: Album::new(AlbumId(1), "Trip") }).unwrap();
        let smart = Album { smart: Some(Box::default()), ..Album::new(AlbumId(2), "Best") };
        cat.apply(Op::AddAlbum { album: smart }).unwrap();
        cat.apply(Op::SetLabelName { label: crate::ColorLabel::Red, name: Some("Client".into()) }).unwrap();
        let check = |rule: serde_json::Value| rs(json!({"rules": [rule]})).check(&cat);
        let ok = |rule: serde_json::Value| assert!(check(rule.clone()).is_empty(), "{rule}: {:?}", check(rule.clone()));
        let bad = |rule: serde_json::Value, want: &str| {
            let p = check(rule.clone());
            assert!(p.iter().any(|p| p.message.contains(want)), "{rule}: wanted {want:?}, got {p:?}");
        };
        let r = |field: &str, op: &str, value: serde_json::Value| json!({"field": field, "op": op, "value": value});
        // numbers
        ok(r("rating", "gte", json!(3)));
        ok(r("rating", "gte", json!("4")));
        ok(r("rating", "between", json!([1, 5])));
        ok(r("aperture", "lte", json!("f/4")));
        ok(r("focalLength", "is", json!("50mm")));
        bad(r("rating", "gte", json!("abc")), "needs a number");
        bad(r("rating", "gte", json!(7)), "no rating 0–5 is ≥ 7");
        bad(r("iso", "between", json!([100])), "two");
        bad(r("iso", "between", json!("100")), "two");
        ok(r("shutterSpeed", "lte", json!("1/60")));
        bad(r("shutterSpeed", "lte", json!("fast")), "1/250");
        // dates
        for d in ["2026", "2026-08", "2026-08-14", "2026-08-14T10:00:00"] {
            ok(r("captureDate", "is", json!(d)));
        }
        ok(r("captureDate", "between", json!(["2026-01", "2026-12"])));
        for d in [json!("banana"), json!("2026-13"), json!("2026-02-30"), json!(""), json!(2026)] {
            bad(r("captureDate", "after", d), "needs a date");
        }
        bad(r("captureDate", "between", json!(["2026-12", "2026-01"])), "after the second");
        bad(r("captureDate", "between", json!(["", "2026"])), "needs a date");
        ok(r("captureDate", "inLast", json!({"n": 2, "unit": "weeks"})));
        ok(r("captureDate", "inLast", json!(7)));
        bad(r("captureDate", "inLast", json!({"n": 0, "unit": "days"})), "more than 0");
        bad(r("captureDate", "notInLast", json!({"n": 3, "unit": "fortnights"})), "fortnights");
        ok(r("captureDate", "isEmpty", json!(null)));
        // choices: the ids, the flag's aliases and a colour label's custom name
        ok(r("kind", "is", json!("raw")));
        ok(r("flag", "is", json!("picked")));
        ok(r("label", "is", json!("client")));
        bad(r("label", "is", json!("pink")), "pink");
        bad(r("kind", "isNot", json!("photo")), "photo");
        // text needs something to look for
        ok(r("title", "contains", json!("kite")));
        ok(r("title", "isEmpty", json!(null)));
        bad(r("title", "contains", json!("  ")), "something to look for");
        bad(r("keywords", "startsWith", json!("")), "something to look for");
        // albums: one that exists, plain or smart
        ok(r("album", "is", json!(1)));
        bad(r("album", "is", json!(999)), "no collection 999");
        ok(r("album", "is", json!(2)));
        // groups: an empty one is a mistake; problems inside one say where they are
        let p = rs(json!({"rules": [r("rating", "gte", json!(3)), {"group": {"match": "any", "rules": []}}]})).check(&cat);
        assert_eq!(p.iter().map(ToString::to_string).collect::<Vec<_>>(), vec!["rule 2: an empty group".to_string()]);
        let p = rs(json!({"rules": [r("rating", "gte", json!(3)), {"group": {"rules": [r("iso", "is", json!(100)), r("rating", "is", json!(9))]}}]}))
            .check(&cat);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].path, vec![1, 1]);
        assert_eq!(p[0].to_string(), "rule 2.2: no rating 0–5 is 9");
        // an empty rule list at the top is "all photos" (or none, for any), not a mistake
        assert!(rs(json!({"rules": []})).check(&cat).is_empty());
    }

    /// The check and the matcher agree. Units are any case, singular or plural, and missing means
    /// days; an unknown unit is refused and matches nothing (it used to count as days, so "week" was
    /// one day). A rating rule is refused only when no rating 0–5 could meet it. A colour label's
    /// custom name matches in any case, accents included. Empty text hints at the right operator.
    #[test]
    fn check_and_matcher_agree() {
        use crate::Op;
        set_now(Some("2026-09-01T00:00:00".into()));
        let mut cat = Catalog::new();
        cat.apply(Op::SetLabelName { label: crate::ColorLabel::Red, name: Some("Été".into()) }).unwrap();
        let p = photo(1); // captured 2026-08-14 (18 days before now), red label, rating 4
        let rule = |field: &str, op: &str, value: serde_json::Value| rs(json!({"rules": [{"field": field, "op": op, "value": value}]}));
        let valid = |r: &RuleSet| r.check(&cat).is_empty();
        for unit in [json!("Days"), json!("DAY"), json!("days"), json!(null)] {
            let r = rule("captureDate", "inLast", json!({"n": 30, "unit": unit}));
            assert!(valid(&r) && r.matches(&p, &cat), "{unit}");
        }
        let r = rule("captureDate", "inLast", json!({"n": 30}));
        assert!(valid(&r) && r.matches(&p, &cat), "no unit is days");
        let week = rule("captureDate", "inLast", json!({"n": 1, "unit": "week"}));
        assert!(valid(&week) && !week.matches(&p, &cat), "a week, not a day: 18 days ago is outside it");
        assert!(rule("captureDate", "inLast", json!({"n": 3, "unit": "Weeks"})).matches(&p, &cat));
        let odd = rule("captureDate", "inLast", json!({"n": 30, "unit": "fortnights"}));
        assert!(!valid(&odd) && !odd.matches(&p, &cat), "an unknown unit is refused and matches nothing");
        // rating: only a rule no rating could meet
        for (op, v) in [("lt", json!(6)), ("gt", json!(-1)), ("isNot", json!(9)), ("between", json!([3, 8]))] {
            assert!(valid(&rule("rating", op, v.clone())), "{op} {v}");
        }
        for (op, v) in [("is", json!(9)), ("gte", json!(7)), ("gt", json!(5)), ("lt", json!(0)), ("between", json!([6, 9]))] {
            assert!(!valid(&rule("rating", op, v.clone())), "{op} {v}");
        }
        // a custom label name, any case, accents too
        let r = rule("label", "is", json!("été"));
        assert!(valid(&r) && r.matches(&p, &cat));
        // "isn't" with nothing points at "isn't empty", the others at "is empty"
        let hint = |op: &str| rule("title", op, json!("")).check(&cat).first().map(|p| p.message.clone()).unwrap_or_default();
        assert!(hint("isNot").contains("isn't empty"), "{}", hint("isNot"));
        assert!(hint("contains").contains("“is empty”"), "{}", hint("contains"));
        set_now(None);
    }

    /// An album is in it or not: Album offers "is" and "isn't", never "≥" or "between".
    #[test]
    fn album_rules_are_is_or_isnt() {
        assert_eq!(field_kind("album"), Some(Kind::Album));
        let ops: Vec<&str> = ops_for(Kind::Album).iter().map(|o| o.0).collect();
        assert_eq!(ops, ["is", "isNot"]);
        let r = rs(json!({"rules": [{"field": "album", "op": "gte", "value": 1}]}));
        assert_eq!(r.check(&Catalog::new()).first().map(|p| p.message.as_str()), Some("`album` has no operator `gte`"));
    }

    /// An Album rule names its album by id, written as a number or a numeric string, the same way
    /// for the check, the matcher and the editor. A folder holds albums, not photos, so it can't be
    /// tested.
    #[test]
    fn album_rule_ids() {
        use crate::{Album, AlbumId, Op};
        assert_eq!(album_rule_id(&json!(3)), Some(AlbumId(3)));
        assert_eq!(album_rule_id(&json!("3")), Some(AlbumId(3)));
        assert_eq!(album_rule_id(&json!(3.0)), Some(AlbumId(3)));
        for v in [json!(1.5), json!(-1), json!("x"), json!(null)] {
            assert_eq!(album_rule_id(&v), None, "{v}");
        }
        let mut cat = Catalog::new();
        cat.apply(Op::AddAlbum { album: Album { folder: true, ..Album::new(AlbumId(4), "Trips") } }).unwrap();
        let p = rs(json!({"rules": [{"field": "album", "op": "is", "value": 4}]})).check(&cat);
        assert!(p.first().is_some_and(|p| p.message.contains("folder")), "{p:?}");
    }

    /// Album rules saved before Album offered only "is" / "isn't" (≥, between… from when it was a
    /// number field) always meant "isn't" to the matcher; upgrading says so, so they check again.
    #[test]
    fn old_album_operators_upgrade_to_isnt() {
        let mut r = rs(json!({"rules": [
            {"field": "album", "op": "gte", "value": 1},
            {"field": "album", "op": "is", "value": 1},
            {"field": "rating", "op": "gte", "value": 3},
            {"group": {"rules": [{"field": "album", "op": "between", "value": [1, 2]}]}}
        ]}));
        r.upgrade();
        let ops = serde_json::to_value(&r).unwrap().to_string();
        assert!(ops.contains(r#""field":"album","op":"isNot","value":1"#), "{ops}");
        assert!(ops.contains(r#""field":"album","op":"is","value":1"#), "{ops}");
        assert!(ops.contains(r#""field":"rating","op":"gte""#), "other fields keep theirs: {ops}");
        assert!(ops.contains(r#""field":"album","op":"isNot","value":[1,2]"#), "inside groups too: {ops}");
    }

    /// Besides its English message (for agents), a problem names its field and the kind of issue,
    /// so the editor can show "Title: needs something to look for" in any language. Every issue
    /// has its own short text.
    #[test]
    fn problems_name_their_field_and_issue() {
        let cat = Catalog::new();
        let check = |rules: serde_json::Value| rs(json!({"rules": rules})).check(&cat);
        let p = check(json!([{"field": "title", "op": "contains", "value": ""}]));
        assert_eq!((p[0].field.as_deref(), p[0].issue), (Some("title"), Issue::NeedsTextOrEmpty));
        let p = check(json!([{"field": "title", "op": "isNot", "value": ""}]));
        assert_eq!(p[0].issue, Issue::NeedsTextOrNotEmpty);
        // keywords and people say "are empty", and so does their hint
        let p = check(json!([{"field": "keywords", "op": "contains", "value": ""}, {"field": "person", "op": "notContains", "value": " "}]));
        assert_eq!((p[0].issue, p[1].issue), (Issue::NeedsNamesOrEmpty, Issue::NeedsNamesOrNotEmpty));
        assert!(p[0].issue.text().contains("“are empty”") && p[0].message.contains("“are empty”"));
        let p = check(json!([{"field": "rating", "op": "is", "value": 9}, {"group": {"rules": []}}]));
        assert_eq!((p[0].field.as_deref(), p[0].issue), (Some("rating"), Issue::NoRatingMatches));
        assert_eq!((p[1].field.as_deref(), p[1].issue), (None, Issue::EmptyGroup));
        let p = check(json!([{"field": "captureDate", "op": "between", "value": ["2026-12", "2026-01"]}]));
        assert_eq!(p[0].issue, Issue::DatesReversed);
        let p = check(json!([{"field": "album", "op": "is", "value": null}]));
        assert_eq!(p[0].issue, Issue::ChooseAlbum);
        let mut texts: Vec<&str> = Issue::ALL.iter().map(|i| i.text()).collect();
        assert!(texts.iter().all(|t| !t.is_empty()));
        texts.sort_unstable();
        texts.dedup();
        assert_eq!(texts.len(), Issue::ALL.len(), "each issue reads differently");
    }

    /// A rule date reads one way for the check and the matcher: a space works as the "T"
    /// ("2026-10-01 10:00" matches a photo taken then). Imported capture times can carry fractions
    /// of a second and a time zone (EXIF SubSecTime / OffsetTime: "…T10:00:00.250+02:00"), so a
    /// rule may too, after the seconds; anywhere else they are no date.
    #[test]
    fn rule_dates_have_one_reading() {
        let cat = Catalog::new();
        let mut p = photo(1);
        p.captured = Some("2026-10-01T10:00:00".into());
        let rule = |op: &str, v: serde_json::Value| rs(json!({"rules": [{"field": "captureDate", "op": op, "value": v}]}));
        for (op, v) in [
            ("is", json!("2026-10-01 10:00")),
            ("is", json!(" 2026-10-01T10 ")),
            ("between", json!(["2026-10-01 09:00", "2026-10-01 11:00"])),
            ("after", json!("2026-10-01 09:59")),
        ] {
            let r = rule(op, v.clone());
            assert!(r.check(&cat).is_empty() && r.matches(&p, &cat), "{op} {v}");
        }
        // a capture time with a fraction and a zone, as imports write it
        let mut zoned = photo(2);
        zoned.captured = Some("2026-08-14T10:00:00.250+02:00".into());
        for v in ["2026-08-14T10:00:00.250", "2026-08-14T10:00:00.250+02:00", "2026-08-14T10:00:00"] {
            let r = rule("is", json!(v));
            assert!(r.check(&cat).is_empty() && r.matches(&zoned, &cat), "{v}");
        }
        assert!(rule("is", json!("2026-08-14T10:00:00Z")).check(&cat).is_empty());
        for v in [
            "2026-8-14",
            "2026-08-14T1",
            "2026-08-14X10",
            "26-08-14",
            "2026-08-14T25:00",
            "2026-08-14Z",
            "2026-08-14 10:00-05:00",
            "2026-08-14T10:00:00.",
            "2026-08-14T10:00:00+2",
            "2026-08-14T10:00:00+99:99",
            "2026-08-14T10:00:00+18:01",
            "2026-08-14T10:00:00+05:60",
        ] {
            let p = rule("is", json!(v)).check(&cat);
            assert_eq!(p.first().map(|p| p.issue), Some(Issue::NeedsDate), "{v}");
        }
        assert_eq!(rule_date("2026-10-01 10:00"), Ok("2026-10-01T10:00".to_string()));
        assert_eq!(rule_date("2026"), Ok("2026".to_string()));
        for v in ["2026-08-14T10:00:00+18:00", "2026-08-14T10:00:00-05:30", "2026-08-14T10:00:00+05:45"] {
            assert!(rule("is", json!(v)).check(&cat).is_empty(), "{v}");
        }
    }

    /// The field menu shows every rule field once: at the top level or in exactly one group,
    /// and [`FIELDS`] lists them in menu order.
    #[test]
    fn every_field_is_in_the_menu_exactly_once() {
        let menu: Vec<&str> = TOP_LEVEL_FIELDS.iter().chain(FIELD_GROUPS.iter().flat_map(|g| g.1.iter())).copied().collect();
        let fields: Vec<&str> = FIELDS.iter().map(|f| f.0).collect();
        assert_eq!(menu, fields, "the menu and FIELDS list the same fields in the same order");
        for (label, group) in FIELD_GROUPS {
            assert!(!group.is_empty(), "group {label} is empty");
        }
        let mut labels: Vec<&str> = FIELD_GROUPS.iter().map(|g| g.0).collect();
        labels.dedup();
        assert_eq!(labels.len(), FIELD_GROUPS.len(), "group labels are unique");
    }

    #[test]
    fn culling_score_fields_match_analysis() {
        let cat = Catalog::new();
        let mut p = photo(1);
        p.analysis = Some(Analysis {
            sharpness: 70.0,
            clipped: 0.02,
            group: None,
            best: false,
            eyes_open: Some(0.8),
            aesthetic: Some(6.5),
            cull_score: Some(0.7),
            suggested: Some(5),
            ..Analysis::default()
        });
        let m =
            |field: &str, op: &str, value: serde_json::Value| rs(json!({"rules": [{"field": field, "op": op, "value": value}]})).matches(&p, &cat);
        assert!(m("eyesOpen", "gte", json!(0.5)));
        assert!(m("aesthetic", "gte", json!(6.0)));
        assert!(m("cullScore", "gte", json!(0.5)));
        assert!(m("suggestedStars", "gte", json!(4)));
        assert!(!m("suggestedStars", "lte", json!(4)));
        assert!(m("clipped", "lte", json!(0.1)));
        assert!(!m("eyesOpen", "gte", json!(0.9)));
        p.analysis = Some(Analysis { sharpness: 10.0, clipped: 0.0, group: None, best: false, ..Analysis::default() });
        assert!(!rs(json!({"rules": [{"field": "eyesOpen", "op": "gte", "value": 0.0}]})).matches(&p, &cat), "missing eyes-open is not 0");
        assert!(!rs(json!({"rules": [{"field": "suggestedStars", "op": "gte", "value": 1}]})).matches(&p, &cat), "no suggestion is not 0 stars");
        assert!(!rs(json!({"rules": [{"field": "aiAesthetic", "op": "lte", "value": 10}]})).matches(&p, &cat), "an unscored photo has no AI score");
        p.analysis = Some(Analysis { ai_aesthetic: Some(7.5), ..Analysis::default() });
        assert!(rs(json!({"rules": [{"field": "aiAesthetic", "op": "gte", "value": 7}]})).matches(&p, &cat));
        assert!(!rs(json!({"rules": [{"field": "aiAesthetic", "op": "lt", "value": 7}]})).matches(&p, &cat));
    }
}
