//! Reading what the retired slideshow settings left behind (#2065): the four library preferences
//! (`slideshow`, `slideLayout`, `slideOverlays`, `slideTitles` in a library's `prefs.json` or the
//! app store's `shared.json`) and the template files of `<settings>/slideshow-templates/`.
//!
//! Everything is read as loose JSON: a key that is missing, of the wrong type or out of range
//! keeps this crate's default, and the result goes through [`Settings::sanitized`]. Nothing here
//! writes or deletes the old files.
//!
//! **What has no counterpart** in the Slideshow module is dropped, and the ones a person set on
//! purpose are reported as [`Note`]s (typed, so the caller words them in the user's language):
//! the identity plate's colour, image and "behind" switch, the rating stars' anchor, a text
//! shadow's strength, a watermark graphic and its styling, a template's description, tokens with
//! no counterpart or whose format is lost, and a background photo that is not in the library.
//! Dropped without a note, because the module draws them its own way: overlay offsets, per-screen
//! title durations, "prepare previews" (a machine preference, never part of a look), a
//! watermark's text while the watermark is switched off.
//!
//! Sources: own design; the old formats were read from this repository's history (the settings
//! they stored), not copied.

use std::path::Path;

use lcc_engine::bounded_read::{ReadError, read_bounded};
use serde_json::Value;

use crate::settings::{Anchor, Aspect, MAX_OVERLAY_CHARS, MAX_TEXT_OVERLAYS, Settings, Template, TextOverlay, TitleScreen, normalized_template_name};
use crate::tokens::canonical_token;

/// The format tag the old template files carry.
pub const TEMPLATE_FORMAT: &str = lcc_engine::legacy::SLIDESHOW_TEMPLATE_FORMAT;
/// Largest template file read (bytes).
pub const MAX_FILE: u64 = 256 * 1024;
/// Most template files read from one folder.
pub const MAX_FILES: usize = 1000;
/// Directory entries looked at before giving up on a huge folder.
const MAX_SCAN: usize = 20_000;

/// Where in the old settings a token (or a text) sat. (Serializable so a host can keep what did not
/// carry over across a restart, as the typed list it is.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Place {
    /// The text overlay at this position, counting from 1.
    Text(usize),
    /// The watermark.
    Watermark,
}

/// Something in the old settings that did not carry over as it was. A closed list: show it by
/// matching on it (and word it with `tr`), never by reading [`Note`]'s `Display` text, which is
/// English for the log. (Serializable, like [`Place`]: a host keeps the list across a restart and
/// words it when it is shown.)
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Note {
    /// The identity plate had a colour other than white; the module draws it in one fixed colour.
    PlateColor,
    /// The identity plate was drawn behind the photo; the module draws it on top.
    PlateBehind,
    /// The identity plate was a picture; the module draws its text.
    PlateImage,
    /// The rating stars sat at another anchor than the top right of the photo; the module has
    /// no rating position.
    RatingPlace,
    /// The text overlay (counting from 1) had a shadow whose opacity, offset, radius or angle
    /// was changed; the module's shadow has one fixed strength.
    TextShadowStrength { text: usize },
    /// The watermark was a picture; the module draws text only.
    WatermarkImage,
    /// The watermark had its own size, opacity, position, rotation, colour, shadow or vertical
    /// lettering; the module draws it in one fixed style.
    WatermarkStyling,
    /// The template had a description; templates have none now.
    TemplateDescription,
    /// The background picture (library photo id) is not a file of this library, so there is no
    /// backdrop picture.
    BackgroundImage { photo: u64 },
    /// `{date:FORMAT}` became `{Date}`, which is always YYYY-MM-DD.
    DateFormat { place: Place, format: String },
    /// `{name}` (the file name without its extension) became `{Filename}`, which keeps the extension.
    NameKeepsExtension { place: Place },
    /// A token the module does not have (`{folder}`, `{keywords}`, `{seq}`, `{text:Label}`…): it
    /// shows as typed. `tag` is what stood between the braces.
    NoCounterpart { place: Place, tag: String },
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Place::Text(n) => write!(f, "text overlay {n}"),
            Place::Watermark => f.write_str("the watermark"),
        }
    }
}

impl std::fmt::Display for Note {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Note::PlateColor => f.write_str("the identity plate's colour is not kept"),
            Note::PlateBehind => f.write_str("the identity plate is no longer drawn behind the photo"),
            Note::PlateImage => f.write_str("the identity plate picture is not kept (its text is drawn)"),
            Note::RatingPlace => f.write_str("the rating stars' position is not kept"),
            Note::TextShadowStrength { text } => write!(f, "text overlay {text}: the shadow's strength is not kept"),
            Note::WatermarkImage => f.write_str("the watermark picture is not kept"),
            Note::WatermarkStyling => f.write_str("the watermark's own styling is not kept"),
            Note::TemplateDescription => f.write_str("the template's description is not kept"),
            Note::BackgroundImage { photo } => write!(f, "the background picture (photo {photo}) is not a file of this library"),
            Note::DateFormat { place, format } => write!(f, "{place}: the date format {format} is not kept ({{Date}} is YYYY-MM-DD)"),
            Note::NameKeepsExtension { place } => write!(f, "{place}: the file name now shows its extension"),
            Note::NoCounterpart { place, tag } => write!(f, "{place}: {{{tag}}} is not a token here and shows as typed"),
        }
    }
}

/// The file of the catalog photo `id`, for a retired setting that named a photo by id (a template's
/// background picture): the one lookup every host gives [`settings_from_noted`] and
/// [`read_template_folder_noted`]. `None` when the catalog has no such photo, or it is not a file.
pub fn catalog_photo_file(catalog: &lcc_catalog::Catalog, id: u64) -> Option<String> {
    match catalog.photo(lcc_catalog::PhotoId(id)).map(|p| p.source.clone()) {
        Some(lcc_catalog::Source::File { path }) => Some(path),
        _ => None,
    }
}

/// `note` unless it is there already.
fn note(notes: &mut Vec<Note>, n: Note) {
    if !notes.contains(&n) {
        notes.push(n);
    }
}

/// The four old settings sections, as stored.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OldSections<'a> {
    pub playback: Option<&'a Value>,
    pub layout: Option<&'a Value>,
    pub overlays: Option<&'a Value>,
    pub titles: Option<&'a Value>,
}

impl OldSections<'_> {
    /// Whether any section holds anything at all.
    pub fn is_empty(&self) -> bool {
        [self.playback, self.layout, self.overlays, self.titles].iter().all(|s| s.and_then(Value::as_object).is_none_or(|o| o.is_empty()))
    }
}

fn num(o: &Value, k: &str) -> Option<f32> {
    o.get(k).and_then(Value::as_f64).filter(|x| x.is_finite()).map(|x| x as f32)
}

/// Whether `k` is a number that is not `default` (the old default of a setting nobody changed).
fn differs(o: &Value, k: &str, default: f32) -> bool {
    num(o, k).is_some_and(|x| (x - default).abs() > 1e-4)
}

fn flag(o: &Value, k: &str) -> Option<bool> {
    o.get(k).and_then(Value::as_bool)
}

fn clip(s: &str) -> String {
    s.chars().take(MAX_OVERLAY_CHARS).collect()
}

fn text(o: &Value, k: &str) -> Option<String> {
    o.get(k).and_then(Value::as_str).map(clip)
}

/// `"#rrggbb"` or `[r, g, b]` (0–255).
fn color(o: &Value, k: &str) -> Option<[u8; 3]> {
    match o.get(k)? {
        Value::String(s) => {
            // the app's one hex-colour reader (it refuses what `from_str_radix` would take, a leading `+`)
            lcc_color::Rgb8::from_hex(s.trim()).map(|c| [c.0, c.1, c.2])
        }
        Value::Array(a) if a.len() == 3 => {
            let mut c = [0u8; 3];
            for (o, v) in c.iter_mut().zip(a) {
                *o = u8::try_from(v.as_u64()?).ok()?;
            }
            Some(c)
        }
        _ => None,
    }
}

fn anchor(o: &Value) -> Option<Anchor> {
    // template files had the placement flat, the preferences under `place`
    let v = o.get("anchor").or_else(|| o.get("place").and_then(|p| p.get("anchor")))?;
    serde_json::from_value(v.clone()).ok()
}

fn relative_to(o: &Value) -> Option<&str> {
    o.get("relativeTo").or_else(|| o.get("place").and_then(|p| p.get("relativeTo"))).and_then(Value::as_str)
}

fn relative_to_photo(o: &Value) -> bool {
    relative_to(o) == Some("photo")
}

/// The old tokens, as the module's: the ones the module has by name (any case) keep their name
/// (`{iso}` → `{ISO}`), `{file}`, `{name}` and `{shutter}` are renamed, `{exposure}` (shutter and
/// aperture) becomes both tokens. What cannot be carried over stays as typed, and `notes` says so.
pub fn convert_tokens(template: &str, place: Place, notes: &mut Vec<Note>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(rest.get(..open).unwrap_or_default());
        let after = rest.get(open + 1..).unwrap_or_default();
        let Some(close) = after.find('}') else {
            out.push_str(rest.get(open..).unwrap_or_default());
            return out;
        };
        let name = after.get(..close).unwrap_or_default();
        let (base, arg) = match name.split_once(':') {
            Some((b, a)) => (b.trim().to_ascii_lowercase(), Some(a)),
            None => (name.trim().to_ascii_lowercase(), None),
        };
        let module_token = canonical_token(&base);
        match (base.as_str(), arg) {
            // `{date:%d.%m.%Y}` had a format; the module's {Date} has none
            ("date", arg) => {
                out.push_str("{Date}");
                if let Some(f) = arg.map(str::trim).filter(|f| *f != "%Y-%m-%d") {
                    note(notes, Note::DateFormat { place, format: f.to_string() });
                }
            }
            ("exposure", None) => out.push_str("{Exposure} at {Aperture}"),
            ("shutter", None) => out.push_str("{Exposure}"),
            ("file", None) => out.push_str("{Filename}"),
            ("name" | "filename", None) => {
                out.push_str("{Filename}");
                note(notes, Note::NameKeepsExtension { place });
            }
            (_, None) if module_token.is_some() => {
                out.push('{');
                out.push_str(module_token.unwrap_or_default());
                out.push('}');
            }
            _ => {
                out.push('{');
                out.push_str(name);
                out.push('}');
                if !name.trim().is_empty() {
                    note(notes, Note::NoCounterpart { place, tag: name.to_string() });
                }
            }
        }
        rest = after.get(close + 1..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

fn playback(s: &mut Settings, p: &Value) {
    let pb = &mut s.playback;
    let fade = num(p, "fadeDuration");
    if let Some(f) = fade {
        pb.fade_secs = f;
    }
    // the old duration ran from one fade's start to the next one's; the module holds between
    // fades (the fade kept when the old data names none is the module's default, the old one's)
    if let Some(d) = num(p, "slideDuration") {
        pb.slide_secs = (d - fade.unwrap_or(pb.fade_secs).max(0.0)).max(0.1);
    }
    match p.get("fadeColor") {
        Some(Value::Null) => pb.color_fade = false,
        Some(_) => {
            if let Some(c) = color(p, "fadeColor") {
                pb.color_fade = true;
                pb.fade_color = c;
            }
        }
        None => {}
    }
    if let Some(b) = flag(p, "randomOrder") {
        pb.random = b;
    }
    if let Some(b) = flag(p, "repeat") {
        pb.repeat = b;
    }
    if let Some(b) = flag(p, "manual") {
        pb.manual = b;
    }
}

/// `photo_file`: the file of a library photo by id (the old background image was a photo).
fn layout(s: &mut Settings, l: &Value, photo_file: &dyn Fn(u64) -> Option<String>, notes: &mut Vec<Note>) {
    let lay = &mut s.layout;
    if let Some(a) = l.get("aspect").and_then(Value::as_str) {
        lay.aspect = match a {
            "16:9" => Aspect::Wide16x9,
            "4:3" => Aspect::Classic4x3,
            _ => Aspect::Screen,
        };
    }
    // old margins were fractions of the slide's shorter side; the module's are of its width
    // (left, right) and height (top, bottom): convert at the slide's aspect (16:9 for Screen)
    let ratio = lay.aspect.ratio().unwrap_or(16.0 / 9.0);
    let all = num(l, "margins");
    let side = |k: &str| num(l, k).or(all);
    if let Some(m) = side("marginLeft") {
        lay.margins[0] = m / ratio;
    }
    if let Some(m) = side("marginTop") {
        lay.margins[1] = m;
    }
    if let Some(m) = side("marginRight") {
        lay.margins[2] = m / ratio;
    }
    if let Some(m) = side("marginBottom") {
        lay.margins[3] = m;
    }
    if let Some(b) = flag(l, "linkMargins") {
        lay.linked = b;
    }
    if let Some(b) = flag(l, "showGuides") {
        lay.show_guides = b;
    }
    let o = &mut s.options;
    if let Some(b) = flag(l, "zoomToFill") {
        o.zoom_to_fill = b;
    }
    if let Some(b) = flag(l, "strokeBorder") {
        o.stroke = b;
    }
    if let Some(c) = color(l, "strokeColor") {
        o.stroke_color = c;
    }
    if let Some(v) = num(l, "strokeWidth") {
        o.stroke_width = v;
    }
    if let Some(b) = flag(l, "castShadow") {
        o.shadow = b;
    }
    if let Some(v) = num(l, "shadowOpacity") {
        o.shadow_opacity = v;
    }
    if let Some(v) = num(l, "shadowOffset") {
        o.shadow_offset = v;
    }
    if let Some(v) = num(l, "shadowRadius") {
        o.shadow_radius = v;
    }
    if let Some(v) = num(l, "shadowAngle") {
        o.shadow_angle = v;
    }
    let b = &mut s.backdrop;
    if let Some(c) = color(l, "backdropColor") {
        b.color = c;
    }
    if let Some(v) = flag(l, "colorWash") {
        b.wash = v;
    }
    if let Some(c) = color(l, "washColor") {
        b.wash_color = c;
    }
    if let Some(v) = num(l, "washOpacity") {
        b.wash_opacity = v;
    }
    if let Some(v) = num(l, "washAngle") {
        b.wash_angle = v;
    }
    if let Some(photo) = l.get("backgroundImage").and_then(Value::as_u64) {
        match photo_file(photo) {
            Some(file) => b.image = file,
            None => note(notes, Note::BackgroundImage { photo }),
        }
    }
    if let Some(v) = num(l, "backgroundOpacity") {
        b.image_opacity = v;
    }
}

/// Whether a text overlay's shadow has a strength other than the old default (the flat
/// `shadowOpacity`… of a template file, or the `opacity`… of a preference's `shadow` object).
fn shadow_strength_changed(t: &Value) -> bool {
    const FLAT: [(&str, f32); 4] = [("shadowOpacity", 0.6), ("shadowOffset", 0.004), ("shadowRadius", 0.004), ("shadowAngle", -45.0)];
    const NESTED: [(&str, f32); 4] = [("opacity", 0.6), ("offset", 0.004), ("radius", 0.004), ("angle", -45.0)];
    FLAT.iter().any(|(k, d)| differs(t, k, *d)) || t.get("shadow").is_some_and(|sh| NESTED.iter().any(|(k, d)| differs(sh, k, *d)))
}

/// Whether the old watermark was styled beyond what the module's fixed style draws (the old
/// defaults are not styling).
fn watermark_styled(w: &Value) -> bool {
    differs(w, "size", 0.035)
        || differs(w, "opacity", 0.7)
        || ["insetX", "insetY", "inset"].iter().any(|k| differs(w, k, 0.025))
        || w.get("rotation").and_then(Value::as_u64).is_some_and(|r| r != 0)
        || flag(w, "vertical") == Some(true)
        || flag(w, "shadow") == Some(false)
        || color(w, "color").is_some_and(|c| c != [255; 3])
        || anchor(w).is_some_and(|a| a != Anchor::BottomRight)
}

fn overlays(s: &mut Settings, o: &Value, notes: &mut Vec<Note>) {
    let v = &mut s.overlays;
    if let Some(p) = o.get("identityPlate").filter(|p| p.is_object()) {
        if let Some(b) = flag(p, "enabled") {
            v.identity_plate = b;
        }
        if let Some(t) = text(p, "text") {
            v.plate_text = t;
        }
        if let Some(x) = num(p, "size") {
            v.plate_size = x;
        }
        if let Some(x) = num(p, "opacity") {
            v.plate_opacity = x;
        }
        if let Some(a) = anchor(p) {
            v.plate_anchor = a;
        }
        if color(p, "color").is_some_and(|c| c != [255; 3]) {
            note(notes, Note::PlateColor);
        }
        if flag(p, "behind") == Some(true) {
            note(notes, Note::PlateBehind);
        }
        if p.get("image").and_then(Value::as_str).is_some_and(|i| !i.trim().is_empty()) {
            note(notes, Note::PlateImage);
        }
    }
    if let Some(r) = o.get("ratingStars").filter(|r| r.is_object()) {
        if let Some(b) = flag(r, "enabled") {
            v.rating = b;
        }
        if let Some(c) = color(r, "color") {
            v.rating_color = c;
        }
        if let Some(x) = num(r, "size") {
            v.rating_size = x;
        }
        let moved = anchor(r).is_some_and(|a| a != Anchor::TopRight) || relative_to(r).is_some_and(|t| t != "photo");
        if v.rating && moved {
            note(notes, Note::RatingPlace);
        }
    }
    if let Some(list) = o.get("texts").and_then(Value::as_array) {
        v.texts = list
            .iter()
            .filter(|t| t.is_object())
            .take(MAX_TEXT_OVERLAYS)
            .enumerate()
            .map(|(i, t)| {
                let d = TextOverlay::default();
                let shadow = match t.get("shadow") {
                    Some(Value::Bool(b)) => *b,
                    Some(sh @ Value::Object(_)) => flag(sh, "on").unwrap_or(d.shadow),
                    _ => d.shadow,
                };
                if shadow && shadow_strength_changed(t) {
                    note(notes, Note::TextShadowStrength { text: i + 1 });
                }
                TextOverlay {
                    text: text(t, "text").map_or(d.text.clone(), |x| convert_tokens(&x, Place::Text(i + 1), notes)),
                    anchor: anchor(t).unwrap_or(d.anchor),
                    on_photo: relative_to_photo(t),
                    size: num(t, "size").unwrap_or(d.size),
                    color: color(t, "color").unwrap_or(d.color),
                    opacity: num(t, "opacity").unwrap_or(d.opacity),
                    shadow,
                }
            })
            .collect();
    }
    let shown = flag(o, "showWatermark").unwrap_or(false);
    let w = o.get("watermark");
    let mark = match w {
        Some(Value::String(t)) => Some(clip(t)),
        Some(w @ Value::Object(_)) => text(w, "text"),
        _ => None,
    };
    if shown {
        if let Some(w) = w.filter(|w| w.is_object()) {
            if w.get("image").and_then(Value::as_str).is_some_and(|i| !i.trim().is_empty()) {
                note(notes, Note::WatermarkImage);
            }
            if watermark_styled(w) {
                note(notes, Note::WatermarkStyling);
            }
        }
        if let Some(m) = mark.filter(|m| !m.trim().is_empty()) {
            v.watermark = convert_tokens(&m, Place::Watermark, notes);
        }
    }
}

/// `plate_color`: the identity plate's colour, which a title screen's text has when it does not
/// override it.
fn screen(dst: &mut TitleScreen, t: &Value, plate_color: [u8; 3]) {
    if let Some(b) = flag(t, "enabled") {
        dst.enabled = b;
    }
    if let Some(c) = color(t, "color") {
        dst.color = c;
    }
    let content = t.get("content").and_then(Value::as_str).unwrap_or("identityPlate");
    dst.plate = content == "identityPlate";
    dst.text = if content == "text" { text(t, "text").unwrap_or_default() } else { String::new() };
    // the old plate or text was drawn in `textColor` only when `overrideColor` was on, else in the plate's colour
    dst.text_color = if flag(t, "overrideColor") == Some(true) { color(t, "textColor").unwrap_or([255; 3]) } else { plate_color };
    if let Some(x) = num(t, "scale") {
        dst.size = x;
    }
}

fn titles(s: &mut Settings, t: &Value, plate_color: [u8; 3]) {
    if let Some(i) = t.get("intro").filter(|v| v.is_object()) {
        screen(&mut s.titles.intro, i, plate_color);
    }
    if let Some(e) = t.get("ending").filter(|v| v.is_object()) {
        screen(&mut s.titles.ending, e, plate_color);
    }
}

/// The module's settings closest to the old ones (unknowns kept at the defaults), and what did
/// not carry over ([`Note`]s, each once). `photo_file` gives the file of a library photo by id.
pub fn settings_from_noted(old: &OldSections<'_>, photo_file: &dyn Fn(u64) -> Option<String>) -> (Settings, Vec<Note>) {
    // text converted from the retired settings keeps saying what it said
    let mut s = Settings { text_codes: lcc_layout::tokens::TextCodes::EARLIER, ..Settings::default() };
    let mut notes = Vec::new();
    let plate_color = old.overlays.and_then(|o| o.get("identityPlate")).and_then(|p| color(p, "color")).unwrap_or([255; 3]);
    if let Some(p) = old.playback.filter(|v| v.is_object()) {
        playback(&mut s, p);
    }
    if let Some(l) = old.layout.filter(|v| v.is_object()) {
        layout(&mut s, l, photo_file, &mut notes);
    }
    if let Some(o) = old.overlays.filter(|v| v.is_object()) {
        overlays(&mut s, o, &mut notes);
    }
    if let Some(t) = old.titles.filter(|v| v.is_object()) {
        titles(&mut s, t, plate_color);
    }
    (s.sanitized(), notes)
}

/// [`settings_from_noted`] without the notes (the earlier callers; use the other one to tell the
/// user what was left behind).
pub fn settings_from(old: &OldSections<'_>, photo_file: &dyn Fn(u64) -> Option<String>) -> Settings {
    settings_from_noted(old, photo_file).0
}

/// A template read from a document or a file, and what did not carry over.
#[derive(Clone, Debug, PartialEq)]
pub struct Imported {
    pub template: Template,
    pub notes: Vec<Note>,
}

/// A template document: the module's own (`{name, folder?, settings}`, as Export Template
/// writes it) or an old one (`{format, version, name, playback, layout, overlays, titles}`).
/// `photo_file` gives the file of a library photo by id (an old template's background picture);
/// `fallback_name` names a template that has no name of its own (the old app used the file's name).
pub fn template_from_doc_noted(doc: &Value, photo_file: &dyn Fn(u64) -> Option<String>, fallback_name: Option<&str>) -> Result<Imported, String> {
    let Some(o) = doc.as_object() else { return Err("not a slideshow template (not a JSON object)".into()) };
    let name = o
        .get("name")
        .and_then(Value::as_str)
        .and_then(normalized_template_name)
        .or_else(|| fallback_name.and_then(normalized_template_name))
        .ok_or("the template has no name")?;
    if let Some(f) = o.get("format") {
        if f.as_str() != Some(TEMPLATE_FORMAT) {
            return Err(format!("not a slideshow template (format {f})"));
        }
        // (a missing version is read as 1; a present one must be a whole number from 1)
        match o.get("version").map(|v| v.as_u64().ok_or(v)) {
            None | Some(Ok(1)) => {}
            Some(Ok(v)) if v > 1 => return Err("made by a newer version (template version above 1)".into()),
            Some(Ok(_)) | Some(Err(_)) => return Err("`version` must be a whole number from 1".into()),
        }
        let old = OldSections { playback: o.get("playback"), layout: o.get("layout"), overlays: o.get("overlays"), titles: o.get("titles") };
        let (settings, mut notes) = settings_from_noted(&old, photo_file);
        if o.get("description").and_then(Value::as_str).is_some_and(|d| !d.trim().is_empty()) {
            note(&mut notes, Note::TemplateDescription);
        }
        return Ok(Imported { template: Template { name, folder: None, settings }, notes });
    }
    let settings = o.get("settings").ok_or("not a slideshow template (no settings)")?;
    let settings = Settings::from_json(settings)?;
    let folder = o.get("folder").and_then(Value::as_str).and_then(normalized_template_name);
    Ok(Imported { template: Template { name, folder, settings }, notes: Vec::new() })
}

/// [`template_from_doc_noted`] without the notes, the background picture and the fallback name.
pub fn template_from_doc(doc: &Value) -> Result<Template, String> {
    template_from_doc_noted(doc, &|_| None, None).map(|i| i.template)
}

/// Read one template file (at most [`MAX_FILE`] bytes, read through the bounded reader: a file
/// that grows after it was looked at, a pipe or a device is refused, never read whole). A
/// template with no name of its own takes the file's.
pub fn read_template_noted(path: &Path, photo_file: &dyn Fn(u64) -> Option<String>) -> Result<Imported, String> {
    let bytes = read_bounded(path, MAX_FILE).map_err(|e| match e {
        ReadError::TooLarge(_) => format!("{}: larger than {} KB", path.display(), MAX_FILE / 1024),
        ReadError::NotAFile => format!("{}: not a file", path.display()),
        ReadError::Io(e) => format!("{}: {e}", path.display()),
    })?;
    let doc: Value = serde_json::from_slice(&bytes).map_err(|e| format!("{}: not JSON ({e})", path.display()))?;
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned());
    template_from_doc_noted(&doc, photo_file, stem.as_deref()).map_err(|e| format!("{}: {e}", path.display()))
}

/// [`read_template_noted`] without the notes and the background picture.
pub fn read_template(path: &Path) -> Result<Template, String> {
    read_template_noted(path, &|_| None).map(|i| i.template)
}

/// What a folder of old template files held.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FolderRead {
    /// The templates read, by file name (case-insensitive), at most [`MAX_FILES`].
    pub templates: Vec<Imported>,
    /// Files left out, each "path: why" (not JSON, too large, a newer version…).
    pub problems: Vec<String>,
    /// More than [`MAX_FILES`] template files: this many were not read.
    pub files_over_cap: usize,
    /// More than [`MAX_SCAN`] directory entries: the rest were not looked at.
    pub scan_truncated: bool,
    /// Directory entries the system could not read (counted, not listed).
    pub unreadable_entries: usize,
    /// The folder exists but could not be listed (a missing folder is no templates and no error).
    pub list_error: Option<String>,
}

impl FolderRead {
    /// Everything that was left out, as one English line each (for the log; the fields have it
    /// for a message in the user's language).
    pub fn problem_lines(&self, dir: &Path) -> Vec<String> {
        let d = dir.display();
        let mut out = Vec::new();
        out.extend(self.list_error.as_ref().map(|e| format!("{d}: {e}")));
        if self.scan_truncated {
            out.push(format!("{d}: only the first {MAX_SCAN} entries were looked at"));
        }
        if self.unreadable_entries > 0 {
            out.push(format!("{d}: {} entries could not be read", self.unreadable_entries));
        }
        if self.files_over_cap > 0 {
            out.push(format!("{d}: only the first {MAX_FILES} templates were read ({} more were left out)", self.files_over_cap));
        }
        out.extend(self.problems.iter().cloned());
        out
    }
}

/// Every old template file in `dir` (`*.json` in any case, by file name; at most [`MAX_FILES`])
/// and why the others were skipped. A missing folder is no templates and no problem.
pub fn read_template_folder_noted(dir: &Path, photo_file: &dyn Fn(u64) -> Option<String>) -> FolderRead {
    read_folder(dir, MAX_SCAN, MAX_FILES, photo_file)
}

fn read_folder(dir: &Path, max_scan: usize, max_files: usize, photo_file: &dyn Fn(u64) -> Option<String>) -> FolderRead {
    let mut r = FolderRead::default();
    let listing = match lcc_readcap::list_dir_capped(dir, max_scan) {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return r,
        Err(e) => {
            r.list_error = Some(e.to_string());
            return r;
        }
    };
    let files_of: Vec<std::path::PathBuf> = listing.entries.iter().map(std::fs::DirEntry::path).collect();
    let mut files: Vec<std::path::PathBuf> = files_of.into_iter().filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json"))).collect();
    r.unreadable_entries += listing.unreadable;
    r.scan_truncated = listing.truncated;
    let key = |p: &std::path::PathBuf| (p.file_name().map(|n| n.to_string_lossy().to_lowercase()), p.clone());
    files.sort_by_key(key);
    if files.len() > max_files {
        r.files_over_cap = files.len() - max_files;
        files.truncate(max_files);
    }
    for f in files {
        match read_template_noted(&f, photo_file) {
            Ok(t) => r.templates.push(t),
            Err(e) => r.problems.push(e),
        }
    }
    r
}

/// [`read_template_folder_noted`] without the notes and the background pictures: the templates,
/// and everything left out as lines of text.
pub fn read_template_folder(dir: &Path) -> (Vec<Template>, Vec<String>) {
    let r = read_template_folder_noted(dir, &|_| None);
    let problems = r.problem_lines(dir);
    (r.templates.into_iter().map(|i| i.template).collect(), problems)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::settings::MAX_NAME_CHARS;

    /// A scratch folder of this test (removed first, so a crashed earlier run leaves nothing behind).
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("lcc-slideshow-legacy-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sections(overlays: &Value) -> Settings {
        settings_from(&OldSections { overlays: Some(overlays), ..Default::default() }, &|_| None)
    }

    #[test]
    fn converted_settings_keep_the_earlier_text_code_rules() {
        assert_eq!(sections(&serde_json::json!({})).text_codes, lcc_layout::tokens::TextCodes::EARLIER);
    }

    fn noted(playback: Option<&Value>, layout: Option<&Value>, overlays: Option<&Value>, titles: Option<&Value>) -> (Settings, Vec<Note>) {
        settings_from_noted(&OldSections { playback, layout, overlays, titles }, &|_| None)
    }

    fn tokens(t: &str) -> (String, Vec<Note>) {
        let mut notes = Vec::new();
        let out = convert_tokens(t, Place::Text(1), &mut notes);
        (out, notes)
    }

    /// An old template document of `name` padded with an unknown key to exactly `size` bytes.
    fn template_of_size(name: &str, size: usize) -> Vec<u8> {
        let doc = |pad: usize| json!({"format": TEMPLATE_FORMAT, "version": 1, "name": name, "pad": "x".repeat(pad)}).to_string().into_bytes();
        let base = doc(0).len();
        let bytes = doc(size - base);
        assert_eq!(bytes.len(), size);
        bytes
    }

    #[test]
    fn old_preferences_carry_over_where_they_map() {
        let playback =
            json!({"slideDuration": 6.0, "fadeDuration": 1.5, "fadeColor": "#102030", "randomOrder": true, "repeat": false, "manual": true});
        let layout = json!({"marginLeft": 0.16, "marginTop": 0.1, "aspect": "16:9", "zoomToFill": true, "strokeBorder": true,
            "strokeColor": [1, 2, 3], "backdropColor": "#ff0000", "colorWash": true, "backgroundImage": 7, "backgroundOpacity": 0.25});
        let overlays = json!({"identityPlate": {"enabled": true, "text": "Me", "place": {"anchor": "topRight"}},
            "ratingStars": {"enabled": true}, "texts": [{"text": "{file} · {date:%Y}", "relativeTo": "photo", "shadow": {"on": false}}],
            "showWatermark": true, "watermark": {"text": "© {creator}"}});
        let titles =
            json!({"intro": {"enabled": true, "content": "text", "text": "Hello", "overrideColor": true, "textColor": "#00ff00", "scale": 0.1}});
        let old = OldSections { playback: Some(&playback), layout: Some(&layout), overlays: Some(&overlays), titles: Some(&titles) };
        let s = settings_from(&old, &|id| (id == 7).then(|| "/photos/bg.jpg".to_string()));
        assert_eq!((s.playback.slide_secs, s.playback.fade_secs), (4.5, 1.5));
        assert!(s.playback.color_fade && s.playback.random && !s.playback.repeat && s.playback.manual);
        assert_eq!(s.playback.fade_color, [0x10, 0x20, 0x30]);
        assert_eq!(s.layout.aspect, Aspect::Wide16x9);
        assert!((s.layout.margins[0] - 0.09).abs() < 1e-4 && (s.layout.margins[1] - 0.1).abs() < 1e-6);
        assert!(s.options.zoom_to_fill && s.options.stroke && s.backdrop.wash);
        assert_eq!((s.options.stroke_color, s.backdrop.color), ([1, 2, 3], [255, 0, 0]));
        assert_eq!((s.backdrop.image.as_str(), s.backdrop.image_opacity), ("/photos/bg.jpg", 0.25));
        assert!(s.overlays.identity_plate && s.overlays.rating);
        assert_eq!((s.overlays.plate_text.as_str(), s.overlays.plate_anchor), ("Me", Anchor::TopRight));
        assert_eq!(s.overlays.texts.len(), 1);
        assert_eq!(s.overlays.texts[0].text, "{Filename} · {Date}");
        assert!(s.overlays.texts[0].on_photo && !s.overlays.texts[0].shadow);
        assert_eq!(s.overlays.watermark, "© {Creator}");
        assert!(s.titles.intro.enabled && !s.titles.intro.plate);
        assert_eq!((s.titles.intro.text.as_str(), s.titles.intro.text_color), ("Hello", [0, 255, 0]));
        assert!(!s.titles.ending.enabled);
        assert!(!old.is_empty() && OldSections::default().is_empty());
    }

    #[test]
    fn old_and_new_template_documents_read() {
        let old = json!({"format": TEMPLATE_FORMAT, "version": 1, "name": " Dark ", "layout": {"backdropColor": "#000000"}, "titles": {}});
        let t = template_from_doc(&old).unwrap();
        assert_eq!((t.name.as_str(), t.settings.backdrop.color), ("Dark", [0, 0, 0]));
        let mine = Template { name: "Mine".into(), folder: Some("Trips".into()), settings: Settings::default() };
        assert_eq!(template_from_doc(&serde_json::to_value(&mine).unwrap()).unwrap(), mine);
        for bad in [
            json!([]),
            json!({"name": ""}),
            json!({"name": "x"}),
            json!({"format": "other", "name": "x"}),
            json!({"format": TEMPLATE_FORMAT, "version": 9, "name": "x"}),
        ] {
            assert!(template_from_doc(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn hostile_old_data_never_panics() {
        let template = json!({"format": TEMPLATE_FORMAT, "name": "x", "playback": [], "layout": null}).to_string();
        let seeds = [
            r##"{"slideDuration": 1e308, "fadeDuration": -1, "fadeColor": [999, -1, "x"], "manual": "yes"}"##,
            r##"{"margins": 1e30, "marginLeft": "wide", "aspect": 5, "strokeColor": "#zzzzzz", "backgroundImage": -3}"##,
            r##"{"identityPlate": [], "texts": [1, null, {"text": "{", "anchor": "nowhere"}, {"text": "{date:%"}], "watermark": 3}"##,
            r##"{"intro": {"content": "text", "text": null, "scale": "big"}, "ending": 4}"##,
            template.as_str(),
        ];
        lcc_fuzzkit::run_json("slideshow.legacy", &seeds, 1500, |s| {
            let Ok(v) = serde_json::from_str::<Value>(s) else { return };
            let old = OldSections { playback: Some(&v), layout: Some(&v), overlays: Some(&v), titles: Some(&v) };
            let (out, _) = settings_from_noted(&old, &|_| Some("x".into()));
            assert_eq!(out.clone().sanitized(), out, "the result is always in range");
            let _ = template_from_doc_noted(&v, &|_| Some("x".into()), Some("stem"));
            let _ = convert_tokens(s, Place::Watermark, &mut Vec::new());
        });
    }

    #[test]
    fn a_template_folder_reads_what_it_can_and_says_what_it_skipped() {
        let dir = scratch("folder");
        std::fs::write(dir.join("a.json"), json!({"format": TEMPLATE_FORMAT, "version": 1, "name": "A"}).to_string()).unwrap();
        std::fs::write(dir.join("b.json"), b"{ not json").unwrap();
        std::fs::write(dir.join("c.json"), vec![b' '; (MAX_FILE + 1) as usize]).unwrap();
        std::fs::write(dir.join("notes.txt"), b"ignored").unwrap();
        let (templates, problems) = read_template_folder(&dir);
        assert_eq!(templates.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["A"]);
        assert_eq!(problems.len(), 2, "{problems:?}");
        let (none, quiet) = read_template_folder(&dir.join("missing"));
        assert!(none.is_empty() && quiet.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- the size and count caps (the retired reader's `bad_files_are_reported_and_skipped` and
    // `thousands_of_templates_are_capped_not_fatal`)

    #[test]
    fn a_template_file_of_exactly_the_cap_reads_and_one_byte_more_is_refused_as_too_large() {
        let dir = scratch("cap");
        let at = dir.join("at.json");
        let over = dir.join("over.json");
        // valid JSON both: only the size cap can refuse the second one
        std::fs::write(&at, template_of_size("At", MAX_FILE as usize)).unwrap();
        std::fs::write(&over, template_of_size("Over", MAX_FILE as usize + 1)).unwrap();
        assert_eq!(read_template(&at).unwrap().name, "At");
        let e = read_template(&over).unwrap_err();
        assert_eq!(e, format!("{}: larger than 256 KB", over.display()));
        // the same through a folder: reported, not read
        let r = read_template_folder_noted(&dir, &|_| None);
        assert_eq!(r.templates.iter().map(|t| t.template.name.as_str()).collect::<Vec<_>>(), ["At"]);
        assert_eq!(r.problems, [e]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn something_that_is_not_a_regular_file_is_refused_not_read() {
        let dir = scratch("notfile");
        let folder = dir.join("folder.json");
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(read_template(&folder).unwrap_err(), format!("{}: not a file", folder.display()));
        let r = read_template_folder_noted(&dir, &|_| None);
        assert!(r.templates.is_empty() && r.problems.len() == 1 && r.problems[0].ends_with("not a file"), "{:?}", r.problems);
        assert!(read_template(&dir.join("missing.json")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_of_more_than_the_cap_reads_the_first_thousand_and_says_so() {
        let dir = scratch("many");
        let body = |i: usize| json!({"format": TEMPLATE_FORMAT, "version": 1, "name": format!("T{i}")}).to_string();
        for i in 0..MAX_FILES {
            std::fs::write(dir.join(format!("T{i:05}.json")), body(i)).unwrap();
        }
        // exactly the cap: all of them, nothing said
        let r = read_template_folder_noted(&dir, &|_| None);
        assert_eq!((r.templates.len(), r.files_over_cap), (MAX_FILES, 0));
        assert!(r.problem_lines(&dir).is_empty());
        // one more, and 49 more: the first thousand by file name, the rest counted and reported
        std::fs::write(dir.join("T99999.json"), body(99999)).unwrap();
        let r = read_template_folder_noted(&dir, &|_| None);
        assert_eq!((r.templates.len(), r.files_over_cap), (MAX_FILES, 1));
        assert_eq!(r.templates.last().map(|t| t.template.name.as_str()), Some("T999"), "the file that sorts last was left out");
        let (templates, lines) = read_template_folder(&dir);
        assert_eq!(templates.len(), MAX_FILES);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("only the first 1000 templates were read (1 more"), "{lines:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_huge_folder_is_looked_at_only_so_far_and_says_so() {
        let dir = scratch("scan");
        for i in 0..5 {
            std::fs::write(dir.join(format!("n{i}.txt")), b"x").unwrap();
        }
        // five entries, room for five: all looked at; room for four: stopped, and said
        assert!(!read_folder(&dir, 5, MAX_FILES, &|_| None).scan_truncated);
        let r = read_folder(&dir, 4, MAX_FILES, &|_| None);
        assert!(r.scan_truncated);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_listed_is_reported_unlike_a_missing_one() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("denied");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let r = read_template_folder_noted(&dir, &|_| None);
        let listable = std::fs::read_dir(&dir).is_ok(); // (running as root: nothing is denied)
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !listable {
            assert!(r.list_error.is_some() && r.templates.is_empty());
            assert_eq!(r.problem_lines(&dir).len(), 1);
        }
        assert_eq!(read_template_folder_noted(&dir.join("missing"), &|_| None), FolderRead::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_files_are_matched_in_any_case_and_read_in_file_name_order() {
        let dir = scratch("order");
        let doc = |n: &str| json!({"format": TEMPLATE_FORMAT, "version": 1, "name": n}).to_string();
        for (file, name) in [("b.json", "B"), ("A.JSON", "A"), ("c.Json", "C"), ("Z.json", "Z")] {
            std::fs::write(dir.join(file), doc(name)).unwrap();
        }
        std::fs::write(dir.join("d.json.txt"), doc("D")).unwrap();
        let names: Vec<String> = read_template_folder_noted(&dir, &|_| None).templates.into_iter().map(|t| t.template.name).collect();
        assert_eq!(names, ["A", "B", "C", "Z"], "by file name ignoring case (the retired reader's order), not Z before a");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- template documents

    #[test]
    fn a_template_without_a_name_takes_its_files_and_a_bad_version_is_refused() {
        let dir = scratch("stem");
        let file = dir.join("Night shift.json");
        std::fs::write(&file, json!({"format": TEMPLATE_FORMAT, "version": 1, "layout": {"backdropColor": "#010203"}}).to_string()).unwrap();
        let t = read_template(&file).unwrap();
        assert_eq!((t.name.as_str(), t.settings.backdrop.color), ("Night shift", [1, 2, 3]));
        std::fs::write(&file, json!({"format": TEMPLATE_FORMAT, "version": 1, "name": "  "}).to_string()).unwrap();
        assert_eq!(read_template(&file).unwrap().name, "Night shift", "a blank name is no name");
        // a document read from memory has no file to take a name from
        assert!(template_from_doc(&json!({"format": TEMPLATE_FORMAT, "version": 1})).is_err());
        // a name is cut at 80 characters and loses its control characters (the retired reader refused such a name, so no old file has one)
        let long = json!({"format": TEMPLATE_FORMAT, "version": 1, "name": format!("{}\n{}", "n".repeat(MAX_NAME_CHARS), "m")});
        assert_eq!(template_from_doc(&long).unwrap().name, "n".repeat(MAX_NAME_CHARS));
        let _ = std::fs::remove_dir_all(&dir);

        let with = |v: Value| json!({"format": TEMPLATE_FORMAT, "name": "x", "version": v});
        assert!(template_from_doc(&with(json!(1))).is_ok());
        assert!(template_from_doc(&json!({"format": TEMPLATE_FORMAT, "name": "x"})).is_ok(), "no version: read as 1");
        for bad in [json!(2), json!(2.5), json!(1.5), json!(0), json!(-1), json!("1"), json!(null), json!([1])] {
            assert!(template_from_doc(&with(bad.clone())).is_err(), "version {bad}");
        }
        let e = template_from_doc(&with(json!(2))).unwrap_err();
        assert!(e.contains("newer version"), "{e}");
    }

    #[test]
    fn an_old_templates_background_photo_is_found_in_this_library_or_reported() {
        let doc = json!({"format": TEMPLATE_FORMAT, "version": 1, "name": "Bg", "layout": {"backgroundImage": 7},
            "description": "my look"});
        let have = |id: u64| (id == 7).then(|| "/photos/bg.jpg".to_string());
        let found = template_from_doc_noted(&doc, &have, None).unwrap();
        assert_eq!(found.template.settings.backdrop.image, "/photos/bg.jpg");
        assert_eq!(found.notes, [Note::TemplateDescription]);
        let missing = template_from_doc_noted(&doc, &|_| None, None).unwrap();
        assert_eq!(missing.template.settings.backdrop.image, "");
        assert_eq!(missing.notes, [Note::BackgroundImage { photo: 7 }, Note::TemplateDescription]);
        // through a file and a folder
        let dir = scratch("bg");
        std::fs::write(dir.join("bg.json"), doc.to_string()).unwrap();
        assert_eq!(read_template_noted(&dir.join("bg.json"), &have).unwrap().template.settings.backdrop.image, "/photos/bg.jpg");
        let r = read_template_folder_noted(&dir, &have);
        assert_eq!(r.templates[0].template.settings.backdrop.image, "/photos/bg.jpg");
        let _ = std::fs::remove_dir_all(&dir);
        // a description that is blank, or no description, is nothing to report
        let blank = json!({"format": TEMPLATE_FORMAT, "version": 1, "name": "x", "description": "  "});
        assert!(template_from_doc_noted(&blank, &|_| None, None).unwrap().notes.is_empty());
    }

    // ---- what the conversion maps (pinned value by value)

    #[test]
    fn layout_margins_aspect_and_fades_convert_as_documented() {
        // 4:3: old fractions of the short side; left/right / (4/3), top/bottom as they are
        let l = json!({"aspect": "4:3", "marginLeft": 0.2, "marginRight": 0.4, "marginTop": 0.1, "marginBottom": 0.3});
        let (s, _) = noted(None, Some(&l), None, None);
        assert_eq!(s.layout.aspect, Aspect::Classic4x3);
        let m = s.layout.margins;
        assert!((m[0] - 0.15).abs() < 1e-5 && (m[2] - 0.3).abs() < 1e-5, "{m:?}");
        assert!((m[1] - 0.1).abs() < 1e-6 && (m[3] - 0.3).abs() < 1e-6, "{m:?}");
        // `margins` is every side that has no value of its own; "screen" and anything else convert at 16:9
        let l = json!({"margins": 0.18, "marginTop": 0.09, "aspect": "screen"});
        let (s, _) = noted(None, Some(&l), None, None);
        assert_eq!(s.layout.aspect, Aspect::Screen);
        let m = s.layout.margins;
        assert!((m[0] - 0.1012).abs() < 1e-3 && (m[2] - m[0]).abs() < 1e-6 && (m[1] - 0.09).abs() < 1e-6 && (m[3] - 0.18).abs() < 1e-6, "{m:?}");
        // fades: a null colour is a cross-fade, a bad one changes nothing, a duration shorter than its fade holds 0.1 s,
        // a negative fade subtracts nothing
        let (s, _) = noted(Some(&json!({"fadeColor": null})), None, None, None);
        assert!(!s.playback.color_fade);
        let (s, _) = noted(Some(&json!({"fadeColor": "#12"})), None, None, None);
        assert!(!s.playback.color_fade && s.playback.fade_color == Settings::default().playback.fade_color);
        let (s, _) = noted(Some(&json!({"slideDuration": 0.5, "fadeDuration": 2.0})), None, None, None);
        assert_eq!((s.playback.slide_secs, s.playback.fade_secs), (0.1, 2.0));
        let (s, _) = noted(Some(&json!({"slideDuration": 3.0, "fadeDuration": -2.0})), None, None, None);
        assert_eq!(s.playback.slide_secs, 3.0);
        // no fadeDuration: the fade the module will use (its default, the old one) is still taken off
        let (s, _) = noted(Some(&json!({"slideDuration": 6.0})), None, None, None);
        assert_eq!(
            (s.playback.slide_secs, s.playback.fade_secs),
            (6.0 - Settings::default().playback.fade_secs, Settings::default().playback.fade_secs)
        );
    }

    #[test]
    fn overlay_defaults_and_forms_convert_as_documented() {
        let (s, _) = noted(None, None, Some(&json!({"texts": [{"shadow": true}, {"shadow": false}, {"shadow": {"on": true}}, {}]})), None);
        assert_eq!(s.overlays.texts.iter().map(|t| t.shadow).collect::<Vec<_>>(), [true, false, true, TextOverlay::default().shadow]);
        // a watermark is shown only when asked for, as a bare string or an object's text
        assert_eq!(sections(&json!({"watermark": "© me"})).overlays.watermark, "");
        assert_eq!(sections(&json!({"showWatermark": false, "watermark": {"text": "© me"}})).overlays.watermark, "");
        assert_eq!(sections(&json!({"showWatermark": true, "watermark": "© me"})).overlays.watermark, "© me");
        assert_eq!(sections(&json!({"showWatermark": true, "watermark": "  "})).overlays.watermark, "");
        // text is cut where every other legacy text is
        let long = "w".repeat(MAX_OVERLAY_CHARS + 50);
        assert_eq!(sections(&json!({"showWatermark": true, "watermark": long})).overlays.watermark.chars().count(), MAX_OVERLAY_CHARS);
        assert_eq!(sections(&json!({"showWatermark": true, "watermark": {"text": long}})).overlays.watermark.chars().count(), MAX_OVERLAY_CHARS);
        assert_eq!(sections(&json!({"identityPlate": {"text": long}})).overlays.plate_text.chars().count(), MAX_OVERLAY_CHARS);
        // title screens: no `content` is the identity plate; a plate screen carries no text
        let (s, _) = noted(None, None, None, Some(&json!({"intro": {"enabled": true, "text": "ignored"}, "ending": {"content": "none"}})));
        assert!(s.titles.intro.plate && s.titles.intro.text.is_empty());
        assert!(!s.titles.ending.plate && s.titles.ending.text.is_empty());
    }

    #[test]
    fn a_title_is_drawn_in_its_own_colour_only_when_it_overrides_the_plates() {
        let plate = json!({"identityPlate": {"color": "#ff8000"}});
        let titles = json!({
            "intro": {"content": "text", "text": "Hi", "overrideColor": false, "textColor": "#00ff00"},
            "ending": {"content": "text", "text": "Bye", "overrideColor": true, "textColor": "#00ff00"}});
        let (s, _) = noted(None, None, Some(&plate), Some(&titles));
        assert_eq!(s.titles.intro.text_color, [255, 128, 0], "not overridden: the identity plate's colour");
        assert_eq!(s.titles.ending.text_color, [0, 255, 0], "overridden: its own");
        // no plate colour, no override: the old default plate colour, white
        let (s, _) = noted(None, None, None, Some(&json!({"intro": {"content": "text", "textColor": "#00ff00"}})));
        assert_eq!(s.titles.intro.text_color, [255, 255, 255]);
        // a plate screen that overrides draws its plate in the override colour too
        let (s, _) = noted(None, None, None, Some(&json!({"intro": {"overrideColor": true, "textColor": "#0000ff"}})));
        assert!(s.titles.intro.plate);
        assert_eq!(s.titles.intro.text_color, [0, 0, 255]);
    }

    #[test]
    fn colours_are_hex_digits_or_three_bytes() {
        let c = |v: Value| color(&json!({"c": v}), "c");
        assert_eq!(c(json!("#0a0B0c")), Some([10, 11, 12]));
        assert_eq!(c(json!("0a0b0c")), Some([10, 11, 12]));
        assert_eq!(c(json!([1, 2, 3])), Some([1, 2, 3]));
        for bad in
            [json!("#+f+f+f"), json!("+12345"), json!("#-00000"), json!("#12345"), json!("#ééééé"), json!([256, 0, 0]), json!([1, 2]), json!(7)]
        {
            assert_eq!(c(bad.clone()), None, "{bad}");
        }
    }

    // ---- tokens

    #[test]
    fn old_tokens_become_the_modules_and_what_has_no_counterpart_is_said() {
        for (old, new) in [
            ("{file}", "{Filename}"),
            ("{title}", "{Title}"),
            ("{caption}", "{Caption}"),
            ("{date}", "{Date}"),
            ("{shutter}", "{Exposure}"),
            ("{aperture}", "{Aperture}"),
            ("{focal}", "{Focal}"),
            ("{iso}", "{ISO}"),
            ("{camera}", "{Camera}"),
            ("{lens}", "{Lens}"),
            ("{rating}", "{Rating}"),
            ("{creator}", "{Creator}"),
            ("{copyright}", "{Copyright}"),
            ("{location}", "{Location}"),
            ("{ FILE }", "{Filename}"),
            ("{Title}", "{Title}"),
        ] {
            let (out, notes) = tokens(old);
            assert_eq!((out.as_str(), notes.len()), (new, 0), "{old}");
        }
        // the old {exposure} was the shutter *and* the aperture
        assert_eq!(tokens("{exposure}"), ("{Exposure} at {Aperture}".to_string(), vec![]));
        // text around tokens, multi-byte text, adjacent tokens, an unterminated or empty brace
        assert_eq!(tokens("ünï {file}{iso}çø").0, "ünï {Filename}{ISO}çø");
        assert_eq!(tokens("open { brace").0, "open { brace");
        assert_eq!(tokens("{").0, "{");
        assert_eq!(tokens("{}"), ("{}".to_string(), vec![]));
        assert_eq!(tokens("{{file}").0, "{{file}", "the inner brace belongs to the name");
    }

    /// The migration decides what a token becomes by the module's own token table
    /// ([`crate::tokens`]): whatever it writes is a token that expands, for every name the module
    /// has and every renamed old one, and a name the module lacks is kept as typed and reported.
    #[test]
    fn the_migration_reads_the_modules_token_table() {
        let mut old: Vec<String> =
            crate::tokens::TOKENS.iter().flat_map(|n| [n.to_ascii_lowercase(), n.to_ascii_uppercase(), n.to_string()]).collect();
        old.extend(["file", "name", "filename", "shutter", "exposure", "date:%d.%m.%Y"].map(String::from));
        for name in &old {
            let (out, notes) = tokens(&format!("{{{name}}}"));
            assert!(!out.contains("{{"), "{name}: {out}");
            // every `{X}` written is a token of the module, spelled as the module spells it
            for piece in out.split('{').skip(1) {
                let written = piece.split('}').next().unwrap_or_default();
                assert_eq!(crate::tokens::canonical_token(written), Some(written), "{name} became {out}");
            }
            assert!(notes.iter().all(|n| !matches!(n, Note::NoCounterpart { .. })), "{name}: {notes:?}");
        }
        // what the module lacks stays as typed, with a note
        for lacking in ["folder", "city", "seq", "Filenames"] {
            let (out, notes) = tokens(&format!("{{{lacking}}}"));
            assert_eq!(out, format!("{{{lacking}}}"));
            assert_eq!(notes.len(), 1, "{lacking}");
        }
    }

    /// An old list of text lines is cut at the same limit settings hold (at, below, above it).
    #[test]
    fn old_text_lines_are_cut_at_the_settings_limit() {
        for (n, kept) in
            [(MAX_TEXT_OVERLAYS - 1, MAX_TEXT_OVERLAYS - 1), (MAX_TEXT_OVERLAYS, MAX_TEXT_OVERLAYS), (MAX_TEXT_OVERLAYS + 1, MAX_TEXT_OVERLAYS)]
        {
            let texts: Vec<Value> = (0..n).map(|i| json!({"text": format!("t{i}")})).collect();
            assert_eq!(sections(&json!({"texts": texts})).overlays.texts.len(), kept, "{n}");
        }
    }

    #[test]
    fn tokens_that_lose_something_are_reported_once_each() {
        let place = Place::Text(1);
        let no = |tag: &str| Note::NoCounterpart { place, tag: tag.into() };
        for tag in [
            "folder",
            "num",
            "ext",
            "headline",
            "keywords",
            "category",
            "city",
            "state",
            "country",
            "serial",
            "job_title",
            "alt_text",
            "extended_description",
            "description_writer",
            "seq",
            "n",
        ] {
            assert_eq!(tokens(&format!("{{{tag}}}")), (format!("{{{tag}}}"), vec![no(tag)]), "{tag}");
        }
        assert_eq!(
            tokens("{seq:3} {text:Couple initials}"),
            ("{seq:3} {text:Couple initials}".to_string(), vec![no("seq:3"), no("text:Couple initials")])
        );
        assert_eq!(tokens("{folder}{folder}").1, [no("folder")]);
        // a format on a token that has none stays as typed
        assert_eq!(tokens("{iso:3}"), ("{iso:3}".to_string(), vec![no("iso:3")]));
        // {date} loses its format unless it was the one {Date} is; {name} keeps its extension now
        assert_eq!(tokens("{date:%Y-%m-%d} {date}").1, []);
        assert_eq!(tokens("{date:%d.%m.%Y}"), ("{Date}".to_string(), vec![Note::DateFormat { place, format: "%d.%m.%Y".into() }]));
        for name in ["{name}", "{filename}"] {
            assert_eq!(tokens(name), ("{Filename}".to_string(), vec![Note::NameKeepsExtension { place }]), "{name}");
        }
        // the notes name where they came from, through the overlays
        let o = json!({"texts": [{"text": "{file}"}, {"text": "{folder}"}], "showWatermark": true, "watermark": "{date:%Y}"});
        let (_, notes) = noted(None, None, Some(&o), None);
        assert_eq!(
            notes,
            [Note::NoCounterpart { place: Place::Text(2), tag: "folder".into() }, Note::DateFormat { place: Place::Watermark, format: "%Y".into() }]
        );
    }

    // ---- what is dropped is said, and what is not dropped is not

    #[test]
    fn what_the_module_cannot_draw_is_reported_and_the_old_defaults_are_not() {
        // the old app stored every key; a settings dump nobody changed says nothing
        let default_place = json!({"anchor": "topLeft", "offsetX": 0.03, "offsetY": 0.03, "relativeTo": "slide"});
        let untouched = json!({
            "identityPlate": {"enabled": true, "text": "Me", "image": "", "size": 0.05, "color": "#ffffff", "opacity": 0.8, "place": default_place, "behind": false},
            "ratingStars": {"enabled": true, "color": "#ebebeb", "size": 0.03,
                "place": {"anchor": "topRight", "offsetX": -0.015, "offsetY": 0.015, "relativeTo": "photo"}},
            "texts": [{"text": "{file}", "size": 0.03, "color": "#ffffff", "opacity": 0.9, "place": {"anchor": "bottom", "relativeTo": "slide"},
                "shadow": {"on": true, "opacity": 0.6, "offset": 0.004, "radius": 0.004, "angle": -45.0}}],
            "showWatermark": true,
            "watermark": {"text": "© me", "vertical": false, "size": 0.035, "opacity": 0.7, "anchor": "bottomRight", "insetX": 0.025, "insetY": 0.025,
                "rotation": 0, "color": [255, 255, 255], "shadow": true, "image": "", "imageWidth": 0.2}});
        assert_eq!(noted(None, None, Some(&untouched), None).1, []);

        let plate = |k: &str, v: Value| json!({"identityPlate": {"enabled": true, k: v}});
        assert_eq!(noted(None, None, Some(&plate("color", json!("#ff0000"))), None).1, [Note::PlateColor]);
        assert_eq!(noted(None, None, Some(&plate("color", json!([1, 2, 3]))), None).1, [Note::PlateColor]);
        assert_eq!(noted(None, None, Some(&plate("behind", json!(true))), None).1, [Note::PlateBehind]);
        assert_eq!(noted(None, None, Some(&plate("image", json!("/logo.png"))), None).1, [Note::PlateImage]);

        let stars = |r: Value| json!({"ratingStars": r});
        assert_eq!(noted(None, None, Some(&stars(json!({"enabled": true, "place": {"anchor": "bottomLeft"}}))), None).1, [Note::RatingPlace]);
        assert_eq!(noted(None, None, Some(&stars(json!({"enabled": true, "anchor": "top", "relativeTo": "photo"}))), None).1, [Note::RatingPlace]);
        assert_eq!(noted(None, None, Some(&stars(json!({"enabled": true, "relativeTo": "slide"}))), None).1, [Note::RatingPlace]);
        assert_eq!(noted(None, None, Some(&stars(json!({"enabled": false, "anchor": "left"}))), None).1, [], "stars that are off are not missed");

        let shadow = |t: Value| json!({"texts": [{"text": "a"}, t]});
        let flat = shadow(json!({"shadow": true, "shadowRadius": 0.02}));
        assert_eq!(noted(None, None, Some(&flat), None).1, [Note::TextShadowStrength { text: 2 }]);
        let nested = shadow(json!({"shadow": {"on": true, "angle": 90.0}}));
        assert_eq!(noted(None, None, Some(&nested), None).1, [Note::TextShadowStrength { text: 2 }]);
        assert_eq!(
            noted(None, None, Some(&shadow(json!({"shadow": false, "shadowRadius": 0.02}))), None).1,
            [],
            "a shadow that is off has no strength to miss"
        );

        let mark = |w: Value| json!({"showWatermark": true, "watermark": w});
        assert_eq!(noted(None, None, Some(&mark(json!({"text": "t", "image": "/m.png"}))), None).1, [Note::WatermarkImage]);
        for styled in [
            json!({"size": 0.1}),
            json!({"opacity": 0.3}),
            json!({"insetX": 0.1}),
            json!({"inset": 0.0}),
            json!({"rotation": 90}),
            json!({"vertical": true}),
            json!({"shadow": false}),
            json!({"color": "#000000"}),
            json!({"anchor": "topLeft"}),
        ] {
            assert_eq!(noted(None, None, Some(&mark(styled.clone())), None).1, [Note::WatermarkStyling], "{styled}");
        }
        let hidden = json!({"showWatermark": false, "watermark": {"image": "/m.png", "size": 0.1}});
        assert_eq!(noted(None, None, Some(&hidden), None).1, [], "a watermark that is off is not missed");
    }

    #[test]
    fn a_background_photo_that_is_not_a_file_of_the_library_is_reported() {
        let l = json!({"backgroundImage": 7});
        let (s, notes) = noted(None, Some(&l), None, None);
        assert_eq!((s.backdrop.image.as_str(), notes), ("", vec![Note::BackgroundImage { photo: 7 }]));
        let (s, notes) = settings_from_noted(&OldSections { layout: Some(&l), ..Default::default() }, &|_| Some("/a.jpg".into()));
        assert_eq!((s.backdrop.image.as_str(), notes), ("/a.jpg", vec![]));
        assert_eq!(noted(None, Some(&json!({"backgroundImage": null})), None, None).1, []);
    }

    #[test]
    fn notes_read_as_english_for_the_log() {
        let all = [
            Note::PlateColor,
            Note::PlateBehind,
            Note::PlateImage,
            Note::RatingPlace,
            Note::TextShadowStrength { text: 2 },
            Note::WatermarkImage,
            Note::WatermarkStyling,
            Note::TemplateDescription,
            Note::BackgroundImage { photo: 7 },
            Note::DateFormat { place: Place::Watermark, format: "%Y".into() },
            Note::NameKeepsExtension { place: Place::Text(3) },
            Note::NoCounterpart { place: Place::Text(1), tag: "folder".into() },
        ];
        let lines: Vec<String> = all.iter().map(Note::to_string).collect();
        assert!(lines.iter().all(|l| !l.trim().is_empty()));
        assert_eq!(lines[11], "text overlay 1: {folder} is not a token here and shows as typed");
        assert_eq!(lines[9], "the watermark: the date format %Y is not kept ({Date} is YYYY-MM-DD)");
    }
}
