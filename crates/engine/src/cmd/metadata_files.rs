//! Metadata preset files: our own `.lcmeta` JSON (import and export), Lightroom Classic metadata
//! presets (`.lrtemplate`, a Lua table with `type = "Metadata"` whose `value` maps
//! `com.adobe.<field>` ids to text), XMP metadata templates (an `x:xmpmeta` packet of IPTC / Dublin
//! Core fields, as File Info templates are saved), and `.zip` bundles of these.
//!
//! Read from the formats' public structure (Lua's table syntax, the XMP and IPTC Core
//! specifications) and black-box observation of files the person exported; no other program's code.
//! Fields with no counterpart here are reported by name (a file whose fields all lack one is refused, with them listed).

use lcc_catalog::CopyrightStatus;
use lcc_meta::CreatorContact;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::metadata::{FIELDS, MetadataPreset};
use super::{CommandSpec, always, bad, cmd, str_param};
use crate::preset_import::{Lua, delocalize, parse_lua};
use crate::{Result, Session};

/// File extension of exported metadata presets (JSON).
pub const META_EXT: &str = "lcmeta";
/// `format` tag of an exported metadata-preset file.
const FILE_FORMAT: &str = "photo.metadataPresets";
/// The `version` this app writes to an exported metadata-preset file and the newest it reads: a file of a later one
/// may mean other things by its fields, so it is refused, as the catalog refuses a newer format.
const FILE_VERSION: u32 = 1;
/// The Lua `type` of a Lightroom Classic metadata preset.
const LR_METADATA_TYPE: &str = "Metadata";
/// One import adds at most this many presets in all (each is indexed and named); the rest are left out and counted.
const MAX_PRESETS: usize = 10_000;
/// Most refused files or zip entries one file's report lists by name; the rest are counted in one line.
const MAX_REFUSED_LISTED: usize = 100;
/// `code` of the warning an import returns when it left presets out because of [`MAX_PRESETS`].
pub const CAP_WARNING_CODE: &str = "metadataPresetCapReached";

#[derive(Serialize, Deserialize)]
struct PresetFile {
    format: String,
    version: u32,
    presets: Vec<MetadataPreset>,
}

/// A metadata preset read from a file, with the fields it couldn't keep.
#[derive(Clone, Debug)]
pub struct Found {
    pub preset: MetadataPreset,
    pub unmapped: Vec<String>,
    pub file: String,
}

/// What reading one file gave: the presets in it (at most the `room` the read was given), the presets past that room
/// (counted, not built), and the files or zip entries that were refused, each with its reason.
#[derive(Clone, Debug, Default)]
pub struct Parsed {
    pub found: Vec<Found>,
    /// Presets that did not fit in the room.
    pub left_out: usize,
    /// `(file or zip entry, reason)`, at most [`MAX_REFUSED_LISTED`].
    pub refused: Vec<(String, String)>,
    /// Refusals past the limit, not listed.
    pub refused_more: usize,
}

impl Parsed {
    /// One preset (a template holds exactly one), or none when there is no room for it.
    fn one(f: Found, room: usize) -> Self {
        if room > 0 { Self { found: vec![f], ..Self::default() } } else { Self { left_out: 1, ..Self::default() } }
    }

    fn refuse(&mut self, what: String, why: String) {
        if self.refused.len() < MAX_REFUSED_LISTED {
            self.refused.push((what, why));
        } else {
            self.refused_more = self.refused_more.saturating_add(1);
        }
    }

    fn absorb(&mut self, other: Parsed) {
        self.found.extend(other.found);
        self.left_out = self.left_out.saturating_add(other.left_out);
        self.refused_more = self.refused_more.saturating_add(other.refused_more);
        for (what, why) in other.refused {
            self.refuse(what, why);
        }
    }

    fn is_empty(&self) -> bool {
        self.found.is_empty() && self.left_out == 0 && self.refused.is_empty() && self.refused_more == 0
    }

    /// The `failed` rows `[file or entry, reason]`; `file` is named on the line that counts the rest.
    fn refused_rows(&self, file: &str) -> Vec<Value> {
        let more =
            (self.refused_more > 0).then(|| json!([file, format!("and {} more files or entries were refused (not listed)", self.refused_more)]));
        self.refused.iter().map(|(what, why)| json!([what, why])).chain(more).collect()
    }
}

/// The presets of one import, in the order its files are read: ONE cap ([`MAX_PRESETS`]) over the whole import, and one
/// count of what it left out. `metadata.importPresets` and `preset.import` both read their files through this, so they
/// agree.
#[derive(Debug, Default)]
pub(crate) struct Gathered {
    found: Vec<Found>,
    left_out: usize,
}

impl Gathered {
    /// Read file `file` (`bytes`) into the import. Whatever was refused, empty or left out of it is a row in `failed`
    /// (`[file or zip entry, reason]`). `false`: it is not a metadata preset file at all (nothing is added to `failed`).
    pub(crate) fn read(&mut self, file: &str, bytes: &[u8], failed: &mut Vec<Value>) -> bool {
        let room = MAX_PRESETS.saturating_sub(self.found.len());
        match parse_bytes(file, bytes, room) {
            Some(Ok(p)) => {
                failed.extend(p.refused_rows(file));
                let Parsed { found, left_out, .. } = p;
                if left_out > 0 {
                    failed.push(json!([
                        file,
                        format!("one import adds at most {MAX_PRESETS} metadata presets: the rest of this file's were not imported")
                    ]));
                }
                self.left_out = self.left_out.saturating_add(left_out);
                self.found.extend(found);
                true
            }
            Some(Err(e)) => {
                failed.push(json!([file, e]));
                true
            }
            None => false,
        }
    }

    /// The presets to add, and how many the cap left out.
    pub(crate) fn finish(self) -> (Vec<Found>, usize) {
        (self.found, self.left_out)
    }
}

/// The typed warnings of an import that left `left_out` presets out (none when it left none out): `code` is
/// [`CAP_WARNING_CODE`], `limit` the cap, `leftOut` the count.
pub(crate) fn cap_warnings(left_out: usize) -> Vec<Value> {
    if left_out == 0 {
        return Vec::new();
    }
    vec![json!({"code": CAP_WARNING_CODE, "limit": MAX_PRESETS, "leftOut": left_out})]
}

pub(crate) fn ext_of(name: &str) -> String {
    std::path::Path::new(name).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

pub(crate) fn stem_of(name: &str, fallback: &str) -> String {
    std::path::Path::new(name)
        .file_stem()
        .map(|s| s.to_string_lossy().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.into())
}

/// Whether preset field `k` holds a list of text.
fn is_list(k: &str) -> bool {
    matches!(k, "keywords" | "supplementalCategories" | "subjectCode")
}

/// Keep the `fields` entries a metadata preset can hold (text; keywords, other categories and
/// subject codes a list of text; a known copyright status); the others are returned by name.
pub fn clean_fields(fields: &Map<String, Value>) -> (Map<String, Value>, Vec<String>) {
    let mut out = Map::new();
    let mut unmapped = Vec::new();
    for (k, v) in fields {
        let ok = FIELDS.contains(&k.as_str())
            && match (k.as_str(), v) {
                (k, Value::Array(a)) if is_list(k) => a.iter().all(Value::is_string),
                ("copyrightStatus", Value::String(s)) => CopyrightStatus::parse(s).is_some(),
                (k, _) if is_list(k) || k == "copyrightStatus" => false,
                (_, Value::String(_)) => true,
                _ => false,
            };
        if ok {
            let v = match v {
                Value::String(s) => Value::String(s.chars().take(64 * 1024).collect()),
                Value::Array(a) => Value::Array(a.iter().take(MAX_PRESETS).cloned().collect()),
                other => other.clone(),
            };
            out.insert(k.clone(), v);
        } else {
            unmapped.push(k.clone());
        }
    }
    (out, unmapped)
}

/// A Lightroom Classic field id (`com.adobe.creatorWorkEmail`) → our preset field.
fn lr_field(id: &str) -> Option<&'static str> {
    let k = id.strip_prefix("com.adobe.").unwrap_or(id).to_ascii_lowercase();
    Some(match k.as_str() {
        "title" => "title",
        "caption" | "description" => "caption",
        "copyright" => "copyright",
        "copyrightstate" | "copyrightstatus" => "copyrightStatus",
        "rightsusageterms" | "usageterms" => "usageTerms",
        "copyrightinfourl" | "copyrighturl" => "copyrightUrl",
        "creator" | "artist" => "creator",
        "creatorjobtitle" => "creatorJobTitle",
        "creatoraddress" => "creatorAddress",
        "creatorcity" => "creatorCity",
        "creatorstate" | "creatorstateprovince" => "creatorState",
        "creatorzip" | "creatorpostalcode" => "creatorPostalCode",
        "creatorcountry" => "creatorCountry",
        "creatorworkphone" | "creatorphone" => "creatorPhone",
        "creatorworkemail" | "creatoremail" => "creatorEmail",
        "creatorworkwebsite" | "creatorwebsite" | "creatorurl" => "creatorWebsite",
        "headline" => "headline",
        "descriptionwriter" | "captionwriter" => "descriptionWriter",
        "iptccategory" | "category" => "category",
        "iptcothercategories" | "othercategories" | "supplementalcategories" => "supplementalCategories",
        "iptcsubjectcode" | "subjectcode" => "subjectCode",
        "location" | "sublocation" => "location",
        "city" => "city",
        "state" | "stateprovince" | "province" => "state",
        "country" => "country",
        "countrycode" | "isocountrycode" => "countryCode",
        "keywords" => "keywords",
        _ => return None,
    })
}

/// Lightroom's copyright states (`copyrighted`, `public domain`, `unknown`) as ours.
fn copyright_state(s: &str) -> Option<&'static str> {
    let k = s.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
    match k.as_str() {
        "copyrighted" => Some("copyrighted"),
        "publicdomain" => Some("publicDomain"),
        "unknown" | "" => Some("unknown"),
        _ => None,
    }
}

/// The metadata preset in a Lightroom Classic `.lrtemplate`, or `None` when the file is another
/// kind of template (develop, export, local adjustment…) or not Lua at all.
fn from_lrtemplate(file: &str, text: &str) -> Option<std::result::Result<Found, String>> {
    let root = parse_lua(text).ok()?;
    let kind = root.get("type").and_then(Lua::str)?;
    if !kind.eq_ignore_ascii_case(LR_METADATA_TYPE) {
        return None;
    }
    let name = root
        .get("title")
        .and_then(Lua::str)
        .or_else(|| root.get("internalName").and_then(Lua::str))
        .map(delocalize)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| stem_of(file, "Metadata Preset"));
    let Some(Lua::Table(_, values)) = root.get("value") else {
        return Some(Err("a metadata preset without a `value` table".into()));
    };
    let mut fields = Map::new();
    let mut unmapped = Vec::new();
    for (id, v) in values.iter().take(MAX_PRESETS) {
        let label = id.strip_prefix("com.adobe.").unwrap_or(id).to_string();
        let Some(field) = lr_field(id) else {
            unmapped.push(label);
            continue;
        };
        let text = match v {
            Lua::Str(s) => Some(s.clone()),
            Lua::Num(n) if n.is_finite() => Some(format!("{n}")),
            _ => None,
        };
        match (field, v) {
            (f, Lua::Table(items, _)) if is_list(f) => {
                let k: Vec<Value> = items.iter().filter_map(Lua::str).map(str::trim).filter(|s| !s.is_empty()).map(|s| json!(s)).collect();
                fields.insert(field.into(), Value::Array(k));
            }
            (f, Lua::Str(s)) if is_list(f) => {
                let k: Vec<Value> = s.split([',', ';']).map(str::trim).filter(|s| !s.is_empty()).map(|s| json!(s)).collect();
                fields.insert(field.into(), Value::Array(k));
            }
            ("copyrightStatus", _) => match text.as_deref().and_then(copyright_state) {
                Some(st) => {
                    fields.insert(field.into(), json!(st));
                }
                None => unmapped.push(label),
            },
            _ => match text {
                Some(t) => {
                    fields.insert(field.into(), json!(t));
                }
                // `true`, tables: nothing a text field can hold
                None => unmapped.push(label),
            },
        }
    }
    let (fields, more) = clean_fields(&fields);
    unmapped.extend(more);
    Some(Ok(Found { preset: MetadataPreset { name, fields: Value::Object(fields) }, unmapped, file: file.to_string() }))
}

/// XMP properties a metadata template may carry that say nothing about the photo (the tool,
/// dates, document ids): never reported.
fn xmp_noise(k: &str) -> bool {
    k.starts_with("xmpMM:") || k.starts_with("rdf:") || k.starts_with("x:") || matches!(k, "xmp:CreatorTool" | "xmp:MetadataDate" | "xmp:ModifyDate")
}

/// The fields of an XMP metadata template, or `None` when the packet is a photo's sidecar or a
/// develop preset (it carries develop, rating or capture settings) or no XMP at all.
fn from_xmp(file: &str, text: &str) -> Option<std::result::Result<Found, String>> {
    let d = lcc_meta::parse_xmp(text).ok()?;
    let props = &d.properties;
    let sidecar_like = props.keys().any(|k| {
        k.starts_with("crs:")
            || k.starts_with("lc:")
            || k.starts_with("exif:")
            || k.starts_with("tiff:")
            || k.starts_with("aux:")
            || k == "xmp:Rating"
    });
    if sidecar_like {
        return None;
    }
    let m = &d.metadata;
    let mut fields = Map::new();
    let mut put = |k: &str, v: Option<&String>| {
        if let Some(v) = v.map(|v| v.trim()).filter(|v| !v.is_empty()) {
            fields.insert(k.into(), json!(v));
        }
    };
    put("title", m.title.as_ref());
    put("caption", m.caption.as_ref());
    put("copyright", m.copyright.as_ref());
    put("headline", m.headline.as_ref());
    put("descriptionWriter", m.description_writer.as_ref());
    put("category", m.category.as_ref());
    put("usageTerms", m.usage_terms.as_ref());
    put("copyrightUrl", m.copyright_url.as_ref());
    put("creator", m.artist.as_ref());
    put("location", m.sublocation.as_ref());
    put("city", m.city.as_ref());
    put("state", m.state.as_ref());
    put("country", m.country.as_ref());
    put("countryCode", m.country_code.as_ref());
    for k in CreatorContact::KEYS {
        put(k, m.contact.get(k));
    }
    if m.copyright_marked.is_some() {
        fields.insert("copyrightStatus".into(), json!(CopyrightStatus::from_marked(m.copyright_marked).id()));
    }
    if !m.keywords.is_empty() {
        fields.insert("keywords".into(), json!(m.keywords));
    }
    if !m.supplemental_categories.is_empty() {
        fields.insert("supplementalCategories".into(), json!(m.supplemental_categories));
    }
    if !m.subject_code.is_empty() {
        fields.insert("subjectCode".into(), json!(m.subject_code));
    }
    const MAPPED: &[&str] = &[
        "dc:title",
        "photoshop:Headline",
        "dc:description",
        "photoshop:CaptionWriter",
        "photoshop:Category",
        "photoshop:SupplementalCategories",
        "Iptc4xmpCore:SubjectCode",
        "dc:rights",
        "dc:creator",
        "dc:subject",
        "xmpRights:UsageTerms",
        "xmpRights:WebStatement",
        "xmpRights:Marked",
        "Iptc4xmpCore:Location",
        "photoshop:City",
        "photoshop:State",
        "photoshop:Country",
        "Iptc4xmpCore:CountryCode",
        "photoshop:AuthorsPosition",
    ];
    let mut unmapped: Vec<String> = props
        .keys()
        .filter(|k| !MAPPED.contains(&k.as_str()) && !k.starts_with("Iptc4xmpCore:CreatorContactInfo") && !xmp_noise(k))
        // a struct's members name the struct once
        .map(|k| k.split('/').next().unwrap_or(k).to_string())
        .collect();
    unmapped.dedup();
    if fields.is_empty() {
        return if unmapped.is_empty() { None } else { Some(Err(format!("no fields this app keeps ({})", unmapped.join(", ")))) };
    }
    Some(Ok(Found {
        preset: MetadataPreset { name: stem_of(file, "Metadata Preset"), fields: Value::Object(fields) },
        unmapped,
        file: file.to_string(),
    }))
}

/// Our own `.lcmeta` file: at most `room` presets are built, the others that have a name are counted in `left_out`.
fn from_native(file: &str, text: &str, room: usize) -> Option<std::result::Result<Parsed, String>> {
    let v: Value = serde_json::from_str(text).ok()?;
    if v.get("format").and_then(Value::as_str) != Some(FILE_FORMAT) {
        return None;
    }
    // (a file with no `version` is read as the first)
    match v.get("version") {
        None | Some(Value::Null) => {}
        Some(version) => match version.as_u64() {
            Some(n) if n <= u64::from(FILE_VERSION) => {}
            Some(n) => return Some(Err(format!("written by a newer version of the app (file format {n}, this one reads up to {FILE_VERSION})"))),
            None => return Some(Err(format!("unreadable `version` ({version})"))),
        },
    }
    let Some(list) = v.get("presets").and_then(Value::as_array) else { return Some(Err("no `presets` list".into())) };
    let mut out = Parsed::default();
    let empty = Map::new();
    let mut nameless = 0usize;
    for p in list {
        let Some(name) = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()) else {
            nameless += 1;
            continue;
        };
        if out.found.len() >= room {
            out.left_out = out.left_out.saturating_add(1);
            continue;
        }
        let (fields, unmapped) = clean_fields(p.get("fields").and_then(Value::as_object).unwrap_or(&empty));
        out.found.push(Found {
            preset: MetadataPreset { name: name.chars().take(256).collect(), fields: Value::Object(fields) },
            unmapped,
            file: file.to_string(),
        });
    }
    if nameless > 0 {
        out.refuse(file.to_string(), format!("{nameless} presets without a name were not imported"));
    }
    if list.is_empty() {
        out.refuse(file.to_string(), "the file lists no metadata presets".into());
    }
    Some(Ok(out))
}

/// The metadata presets in file `file` (`bytes`), at most `room` of them (the others are counted in
/// [`Parsed::left_out`], not built, so a hostile file or bundle cannot make the read allocate past the import's cap), and
/// what was refused or empty; `None` when it holds none of that (another kind of preset, or not a preset at all). Zips
/// are looked into (one level): each file of one that was refused is a row of its own, not a silent gap.
pub fn parse_bytes(file: &str, bytes: &[u8], room: usize) -> Option<std::result::Result<Parsed, String>> {
    let text = || String::from_utf8_lossy(bytes).trim_start_matches('\u{feff}').to_string();
    match ext_of(file).as_str() {
        "lrtemplate" => from_lrtemplate(file, &text()).map(|r| r.map(|f| Parsed::one(f, room))),
        "xmp" => from_xmp(file, &text()).map(|r| r.map(|f| Parsed::one(f, room))),
        "zip" => {
            let entries = crate::preset_import::read_zip_noting(bytes)?;
            let mut out = Parsed::default();
            for (inner, data) in entries {
                let at = format!("{file}/{inner}");
                if ext_of(&inner) == "zip" {
                    out.refuse(at, "a zip inside a zip: metadata presets in it are not read".into());
                    continue;
                }
                match parse_bytes(&at, &data, room.saturating_sub(out.found.len())) {
                    Some(Ok(p)) => out.absorb(p),
                    Some(Err(e)) => out.refuse(at, e),
                    // not a metadata preset: a develop preset or another file of the bundle
                    None => {}
                }
            }
            (!out.is_empty()).then_some(Ok(out))
        }
        e if e == META_EXT || e == "json" => from_native(file, &text(), room),
        _ => None,
    }
}

/// [`free_name`] for many names in a row: the names in use (compared ignoring ASCII case) are kept
/// in a set, each name given out is added to it, and the next number to try is remembered per
/// name, so naming thousands of presets that share a name stays linear.
pub(crate) struct FreeNames {
    taken: std::collections::HashSet<String>,
    next: std::collections::HashMap<String, u32>,
}

impl FreeNames {
    pub(crate) fn new<'a>(in_use: impl IntoIterator<Item = &'a str>) -> Self {
        Self { taken: in_use.into_iter().map(str::to_ascii_lowercase).collect(), next: std::collections::HashMap::new() }
    }

    /// `name`, or `name (2)`, `name (3)`… — the first not in use, as [`free_name`] gives it; it is
    /// in use from now on.
    pub(crate) fn claim(&mut self, name: &str) -> String {
        let key = name.to_ascii_lowercase();
        let out = if self.taken.contains(&key) {
            let start = self.next.get(&key).copied().unwrap_or(2);
            let taken = &self.taken;
            let found = (start..100_000).find(|i| !taken.contains(&format!("{key} ({i})")));
            if let Some(i) = found {
                self.next.insert(key, i.saturating_add(1));
            }
            found.map_or_else(|| format!("{name} (copy)"), |i| format!("{name} ({i})"))
        } else {
            name.to_string()
        };
        self.taken.insert(out.to_ascii_lowercase());
        out
    }
}

/// `name`, or `name (2)`, `name (3)`… — the first `taken` doesn't know. (Public: the Slideshow module names its templates
/// and saved slideshows the same way.) The plain rule [`FreeNames`] is pinned to by a test (the import itself names through
/// [`FreeNames`], which stays linear for many presets).
pub fn free_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    (2..100_000).map(|i| format!("{name} ({i})")).find(|n| !taken(n)).unwrap_or_else(|| format!("{name} (copy)"))
}

/// Add what was found: an identical preset (same name and fields) is skipped, a different one of
/// a name in use is added as `name (2)`. Saves the library prefs once → the report rows. The names and fields in use
/// are indexed once ([`FreeNames`]), so the time grows with the number of presets, not its square or cube.
pub fn add_found(s: &mut Session, found: Vec<Found>, dry: bool) -> Result<Vec<Value>> {
    let mut names = FreeNames::new(s.metadata_presets.iter().map(|m| m.name.as_str()));
    // a preset as (lower-case name, fields as JSON text: object keys sorted, so equal fields give equal text)
    let key = |name: &str, fields: &Value| (name.to_ascii_lowercase(), fields.to_string());
    let mut have: std::collections::HashSet<(String, String)> = s.metadata_presets.iter().map(|m| key(&m.name, &m.fields)).collect();
    let mut rows = Vec::new();
    let mut changed = false;
    for f in found {
        if have.contains(&key(&f.preset.name, &f.preset.fields)) {
            rows.push(json!({"name": f.preset.name, "file": f.file, "unmapped": f.unmapped, "skipped": true}));
            continue;
        }
        let name = names.claim(&f.preset.name);
        rows.push(json!({"name": name, "file": f.file, "unmapped": f.unmapped, "fields": f.preset.fields}));
        // (a dry run names the presets as the import would, each after the ones before it)
        have.insert(key(&name, &f.preset.fields));
        if !dry {
            s.metadata_presets.push(MetadataPreset { name, fields: f.preset.fields });
            changed = true;
        }
    }
    if changed {
        s.save_prefs()?;
    }
    Ok(rows)
}

pub(crate) fn strings(p: &Value, key: &str) -> Option<Vec<String>> {
    p.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
}

fn import(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "metadata.importPresets";
    let paths = strings(p, "paths").filter(|v| !v.is_empty()).ok_or_else(|| bad(C, "missing `paths`"))?;
    let dry = p.get("dryRun").and_then(Value::as_bool).unwrap_or(false);
    let mut gathered = Gathered::default();
    let mut failed = Vec::new();
    for f in crate::presets::expand_preset_paths(&paths) {
        let bytes = match super::mask_effect_files::read_capped(&f) {
            Ok(b) => b,
            Err(e) => {
                failed.push(json!([f, e]));
                continue;
            }
        };
        // one import adds at most MAX_PRESETS in all (each preset is indexed and named), and says so
        crate::preset_import::forget_unreadable_zip();
        if !gathered.read(&f, &bytes, &mut failed) {
            // (a zip that could not be read says why: it is no metadata preset of the wrong kind)
            failed.push(json!([f, crate::preset_import::take_unreadable_zip().unwrap_or_else(|| "not a metadata preset".into())]));
        }
    }
    let (found, left_out) = gathered.finish();
    let imported = add_found(s, found, dry)?;
    Ok(json!({"imported": imported, "failed": failed, "leftOut": left_out, "warnings": cap_warnings(left_out)}))
}

fn export(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "metadata.exportPresets";
    let path = str_param(p, "path").filter(|x| !x.trim().is_empty()).ok_or_else(|| bad(C, "missing `path`"))?;
    let mut path = std::path::PathBuf::from(path);
    if path.extension().is_none() {
        path.set_extension(META_EXT);
    }
    let names = strings(p, "names");
    let chosen: Vec<MetadataPreset> =
        s.metadata_presets.iter().filter(|m| names.as_ref().is_none_or(|n| n.iter().any(|x| x.eq_ignore_ascii_case(&m.name)))).cloned().collect();
    if chosen.is_empty() {
        return Err(bad(C, "no metadata presets to export (save one first, or check `names`)"));
    }
    let count = chosen.len();
    let text = serde_json::to_string_pretty(&PresetFile { format: FILE_FORMAT.into(), version: FILE_VERSION, presets: chosen })
        .map_err(|e| bad(C, e.to_string()))?;
    let target = path.to_string_lossy().to_string();
    s.check_write_target(&target).map_err(|e| bad(C, e))?;
    crate::export::write_file_durable(&target, text.as_bytes()).map_err(crate::EngineError::Other)?;
    Ok(json!({"path": target, "count": count}))
}

fn rename(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "metadata.renamePreset";
    let name = str_param(p, "name").map(str::trim).ok_or_else(|| bad(C, "missing `name`"))?.to_string();
    let new = str_param(p, "newName").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(C, "missing `newName`"))?.to_string();
    if !new.eq_ignore_ascii_case(&name) && s.metadata_presets.iter().any(|m| m.name.eq_ignore_ascii_case(&new)) {
        return Err(bad(C, format!("a metadata preset `{new}` already exists")));
    }
    let m =
        s.metadata_presets.iter_mut().find(|m| m.name.eq_ignore_ascii_case(&name)).ok_or_else(|| bad(C, format!("no metadata preset `{name}`")))?;
    m.name.clone_from(&new);
    if s.import_defaults.metadata_preset.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(&name)) {
        s.import_defaults.metadata_preset = Some(new);
    }
    s.save_prefs()?;
    Ok(json!(s.metadata_presets))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "metadata.importPresets",
            "Import Metadata Presets",
            [],
            None,
            "{paths: [file or folder], dryRun?}: .lcmeta, Lightroom Classic metadata presets (.lrtemplate), XMP metadata templates and .zip bundles of these; a preset whose name is taken by a different one is added as `name (2)`, an identical one skipped; preset.import (Import Profiles & Presets…) routes these files here too; one import adds at most 10000 presets in all (over every file and zip entry): the rest are counted, not imported → {imported: [{name, file, unmapped: [fields not carried over], fields?, skipped?}], failed: [[file or zip entry, reason]] (a file or bundled entry that was refused or empty, and a file the cap cut), leftOut: presets the cap left out, warnings: [{code: \"metadataPresetCapReached\", limit, leftOut}] (none when nothing was left out)}",
            always,
            import
        ),
        cmd!(
            "metadata.exportPresets",
            "Export Metadata Presets",
            [],
            None,
            "{path, names?: [preset name] (default all)} → {path, count}; writes a .lcmeta JSON file",
            always,
            export
        ),
        cmd!("metadata.renamePreset", "Rename Metadata Preset", [], None, "{name, newName} → presets", always, rename),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The preset field table, the contact keys of `lcc_meta` and the Lightroom field map are three copies of one
    /// list of names: every contact key is a preset field, and each preset field is what Lightroom's field of that name
    /// maps to (so a field added to one table and not the others shows here).
    #[test]
    fn the_preset_field_tables_agree() {
        for k in CreatorContact::KEYS {
            assert!(FIELDS.contains(k), "{k} is a contact key but not a preset field");
        }
        for f in FIELDS {
            assert_eq!(lr_field(&f.to_ascii_lowercase()), Some(*f), "{f}: Lightroom's field of that name");
        }
    }
}
