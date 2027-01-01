//! Slideshow look + playback: the module's panels (Options, Layout, Overlays, Backdrop, Titles,
//! Playback, Music) as one serialisable template. Every length is relative (a fraction of the
//! frame's short edge or sides), so preview, show and export look the same at any size.

use serde::{Deserialize, Serialize};

pub use lcc_engine::export::Anchor;

/// Most text lines (overlays) a slideshow holds.
pub const MAX_TEXT_OVERLAYS: usize = 32;
/// Most music tracks a slideshow holds.
pub const MAX_TRACKS: usize = 64;
/// Longest text (a text line, the identity plate, the watermark, a title screen) kept, in characters.
pub const MAX_OVERLAY_CHARS: usize = 2000;
/// Longest template name kept, in characters.
pub const MAX_NAME_CHARS: usize = 80;

/// Whole slideshow look + playback (a template is these + a name).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub options: Options,
    pub layout: Layout,
    pub overlays: Overlays,
    pub backdrop: Backdrop,
    pub titles: Titles,
    pub playback: Playback,
    pub music: Music,
    /// The rules the overlay text's codes follow; a show saved without it keeps the earlier ones ([`crate::tokens`]).
    #[serde(default = "lcc_layout::tokens::TextCodes::earlier")]
    pub text_codes: lcc_layout::tokens::TextCodes,
}

/// How the photo sits in its cell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Options {
    /// Fill (crop) instead of fit.
    pub zoom_to_fill: bool,
    pub stroke: bool,
    /// Fraction of the short edge.
    pub stroke_width: f32,
    pub stroke_color: [u8; 3],
    pub shadow: bool,
    /// 0..1.
    pub shadow_opacity: f32,
    /// Short-edge fractions.
    pub shadow_offset: f32,
    pub shadow_radius: f32,
    /// Degrees, 0 = right, CCW (−45 = down-right).
    pub shadow_angle: f32,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            zoom_to_fill: false,
            stroke: false,
            stroke_width: 0.004,
            stroke_color: [255, 255, 255],
            shadow: true,
            shadow_opacity: 0.35,
            shadow_offset: 0.012,
            shadow_radius: 0.02,
            shadow_angle: -45.0,
        }
    }
}

/// The slide layout aspect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Aspect {
    /// The frame's own aspect.
    #[default]
    Screen,
    Wide16x9,
    Classic4x3,
}

impl Aspect {
    /// Width / height; `None` = frame aspect.
    pub fn ratio(self) -> Option<f32> {
        match self {
            Aspect::Screen => None,
            Aspect::Wide16x9 => Some(16.0 / 9.0),
            Aspect::Classic4x3 => Some(4.0 / 3.0),
        }
    }
}

/// Photo cell margins.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Layout {
    pub show_guides: bool,
    /// LT RB, fractions of the frame's width (left/right) or height.
    pub margins: [f32; 4],
    /// Moving one moves all four.
    pub linked: bool,
    pub aspect: Aspect,
}

impl Default for Layout {
    fn default() -> Self {
        Layout { show_guides: true, margins: [0.08; 4], linked: true, aspect: Aspect::Screen }
    }
}

/// A slide text line; `{Tokens}` filled per photo (see [`crate::tokens`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TextOverlay {
    pub text: String,
    pub anchor: Anchor,
    /// Anchored to the photo (else the frame).
    pub on_photo: bool,
    /// Text height, fraction of the short edge.
    pub size: f32,
    pub color: [u8; 3],
    pub opacity: f32,
    pub shadow: bool,
}

impl Default for TextOverlay {
    fn default() -> Self {
        TextOverlay {
            text: "{Filename}".into(),
            anchor: Anchor::Bottom,
            on_photo: false,
            size: 0.03,
            color: [230, 230, 230],
            opacity: 1.0,
            shadow: true,
        }
    }
}

/// Plate, rating stars, watermark and text overlays.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Overlays {
    pub identity_plate: bool,
    /// Empty: the UI supplies the plate text.
    pub plate_text: String,
    pub plate_anchor: Anchor,
    pub plate_size: f32,
    pub plate_opacity: f32,
    pub rating: bool,
    pub rating_color: [u8; 3],
    pub rating_size: f32,
    pub rating_opacity: f32,
    pub watermark: String,
    pub texts: Vec<TextOverlay>,
}

impl Default for Overlays {
    fn default() -> Self {
        Overlays {
            identity_plate: false,
            plate_text: String::new(),
            plate_anchor: Anchor::TopLeft,
            plate_size: 0.04,
            plate_opacity: 0.8,
            rating: false,
            rating_color: [220, 220, 220],
            rating_size: 0.03,
            rating_opacity: 1.0,
            watermark: String::new(),
            texts: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Backdrop {
    pub color: [u8; 3],
    pub wash: bool,
    pub wash_color: [u8; 3],
    /// 0..1.
    pub wash_opacity: f32,
    /// Degrees; `wash_color` at this side, nothing at the other.
    pub wash_angle: f32,
    /// File; empty = none.
    pub image: String,
    pub image_opacity: f32,
}

impl Default for Backdrop {
    fn default() -> Self {
        Backdrop {
            color: [24, 24, 24],
            wash: false,
            wash_color: [80, 80, 80],
            wash_opacity: 0.6,
            wash_angle: 90.0,
            image: String::new(),
            image_opacity: 0.5,
        }
    }
}

/// An intro or ending screen.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TitleScreen {
    pub enabled: bool,
    pub color: [u8; 3],
    /// Draw the identity plate (else colour only).
    pub plate: bool,
    pub text: String,
    pub text_color: [u8; 3],
    pub size: f32,
}

impl Default for TitleScreen {
    fn default() -> Self {
        TitleScreen { enabled: false, color: [0, 0, 0], plate: true, text: String::new(), text_color: [230, 230, 230], size: 0.06 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Titles {
    pub intro: TitleScreen,
    pub ending: TitleScreen,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Playback {
    /// Advance only on a key press.
    pub manual: bool,
    /// Hold seconds per slide (fades excluded).
    pub slide_secs: f32,
    /// Cross-fade seconds.
    pub fade_secs: f32,
    /// Fade through a colour, not a cross-fade.
    pub color_fade: bool,
    pub fade_color: [u8; 3],
    pub random: bool,
    pub repeat: bool,
    /// Ken Burns: slowly zoom and pan each slide.
    pub pan_zoom: bool,
    /// 0..1.
    pub pan_zoom_amount: f32,
    /// Draft quality instead of full renders.
    pub draft: bool,
}

impl Default for Playback {
    fn default() -> Self {
        Playback {
            manual: false,
            slide_secs: 4.0,
            fade_secs: 1.0,
            color_fade: false,
            fade_color: [0, 0, 0],
            random: false,
            repeat: true,
            pan_zoom: false,
            pan_zoom_amount: 0.5,
            draft: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Music {
    pub enabled: bool,
    pub tracks: Vec<String>,
    /// Stretch slide durations so the show lasts as long as the music.
    pub fit_to_music: bool,
    /// 0..1.
    pub volume: f32,
    /// −1 (left) .. 1 (right).
    pub balance: f32,
}

impl Default for Music {
    fn default() -> Self {
        Music { enabled: false, tracks: Vec::new(), fit_to_music: false, volume: 0.8, balance: 0.0 }
    }
}

/// What [`Settings::sanitized_noted`] had to cut (or [`Settings::patched`] refused), because the
/// settings held more than a slideshow does. A closed list: callers word it for the user (the `Display` text is English, for a log or
/// an error).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// More than [`MAX_TEXT_OVERLAYS`] text lines: this many were left out.
    TextLines { dropped: usize },
    /// More than [`MAX_TRACKS`] music tracks: this many were left out.
    Tracks { dropped: usize },
    /// This many texts were longer than [`MAX_OVERLAY_CHARS`] characters and were cut.
    LongTexts { count: usize },
}

impl std::fmt::Display for Cut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Cut::TextLines { dropped } => write!(f, "{dropped} text lines past the {MAX_TEXT_OVERLAYS} a slideshow holds"),
            Cut::Tracks { dropped } => write!(f, "{dropped} music tracks past the {MAX_TRACKS} a slideshow holds"),
            Cut::LongTexts { count } => write!(f, "{count} texts longer than {MAX_OVERLAY_CHARS} characters"),
        }
    }
}

/// Settings read from stored or file JSON ([`Settings::load`]): what was kept, and what was not.
#[derive(Clone, Debug, PartialEq)]
pub struct Loaded {
    pub settings: Settings,
    /// What the limits cut.
    pub cuts: Vec<Cut>,
    /// Keys of the JSON that are not settings (dotted paths), left out: a newer version's, or a typo.
    pub ignored: Vec<String>,
}

impl Settings {
    /// Clamp every number into its range and keep the lists and texts within their limits
    /// (settings come from users, agents and files). [`Self::sanitized_noted`] says what was cut.
    pub fn sanitized(self) -> Self {
        self.sanitized_noted().0
    }

    /// [`Self::sanitized`], and what the limits cut (numbers are clamped, not reported).
    pub fn sanitized_noted(mut self) -> (Self, Vec<Cut>) {
        fn c(v: &mut f32, lo: f32, hi: f32, def: f32) {
            *v = if v.is_finite() { v.clamp(lo, hi) } else { def };
        }
        let mut cuts = Vec::new();
        let mut long_texts = 0usize;
        let mut clip = |s: &mut String| {
            if s.chars().nth(MAX_OVERLAY_CHARS).is_some() {
                *s = s.chars().take(MAX_OVERLAY_CHARS).collect();
                long_texts += 1;
            }
        };
        let o = &mut self.options;
        c(&mut o.stroke_width, 0.0, 0.05, 0.004);
        c(&mut o.shadow_opacity, 0.0, 1.0, 0.35);
        c(&mut o.shadow_offset, 0.0, 0.1, 0.012);
        c(&mut o.shadow_radius, 0.0, 0.1, 0.02);
        c(&mut o.shadow_angle, -360.0, 360.0, -45.0);
        for m in &mut self.layout.margins {
            c(m, 0.0, 0.45, 0.08);
        }
        let v = &mut self.overlays;
        c(&mut v.plate_size, 0.005, 0.3, 0.04);
        c(&mut v.plate_opacity, 0.0, 1.0, 0.8);
        c(&mut v.rating_size, 0.005, 0.2, 0.03);
        c(&mut v.rating_opacity, 0.0, 1.0, 1.0);
        let dropped = v.texts.len().saturating_sub(MAX_TEXT_OVERLAYS);
        if dropped > 0 {
            v.texts.truncate(MAX_TEXT_OVERLAYS);
            cuts.push(Cut::TextLines { dropped });
        }
        for t in &mut v.texts {
            c(&mut t.size, 0.005, 0.3, 0.03);
            c(&mut t.opacity, 0.0, 1.0, 1.0);
            clip(&mut t.text);
        }
        clip(&mut v.plate_text);
        clip(&mut v.watermark);
        let b = &mut self.backdrop;
        c(&mut b.wash_opacity, 0.0, 1.0, 0.6);
        c(&mut b.wash_angle, -360.0, 360.0, 90.0);
        c(&mut b.image_opacity, 0.0, 1.0, 0.5);
        for s in [&mut self.titles.intro, &mut self.titles.ending] {
            c(&mut s.size, 0.005, 0.3, 0.06);
            clip(&mut s.text);
        }
        let p = &mut self.playback;
        c(&mut p.slide_secs, 0.1, 600.0, 4.0);
        c(&mut p.fade_secs, 0.0, 30.0, 1.0);
        c(&mut p.pan_zoom_amount, 0.0, 1.0, 0.5);
        let m = &mut self.music;
        let dropped = m.tracks.len().saturating_sub(MAX_TRACKS);
        if dropped > 0 {
            m.tracks.truncate(MAX_TRACKS);
            cuts.push(Cut::Tracks { dropped });
        }
        c(&mut m.volume, 0.0, 1.0, 0.8);
        c(&mut m.balance, -1.0, 1.0, 0.0);
        if long_texts > 0 {
            cuts.push(Cut::LongTexts { count: long_texts });
        }
        (self, cuts)
    }

    /// Parse + sanitize stored or file settings JSON, keeping what it can and saying what it
    /// dropped: a key that is not a setting is left out (a newer version's extra keys must not stop
    /// an older one) and listed in [`Loaded::ignored`]; a missing one is defaulted; a list or text
    /// past its limit is cut and listed in [`Loaded::cuts`]. A request from a caller does not get
    /// this leniency: [`Settings::patched`] refuses a key that isn't a setting and a limit that is
    /// passed. (The one convention: requests are refused, stored files are kept and reported.)
    pub fn load(v: &serde_json::Value) -> Result<Loaded, String> {
        let settings = serde_json::from_value::<Settings>(v.clone()).map_err(|e| format!("bad slideshow settings: {e}"))?;
        let mut unknown = Vec::new();
        unknown_keys(&schema()?, v, "", &mut unknown);
        let (settings, cuts) = settings.sanitized_noted();
        Ok(Loaded { settings, cuts, ignored: unknown.into_iter().map(|(k, _)| k).collect() })
    }

    /// [`Self::load`] without the report.
    pub fn from_json(v: &serde_json::Value) -> Result<Settings, String> {
        Settings::load(v).map(|l| l.settings)
    }

    /// Deep-merge a partial settings JSON `patch` into these settings, for a request. A key that is
    /// not a setting (`playback.slideDuration`, a misspelling) is an error naming it and the keys that
    /// are there, not a silent no-op: the caller meant something, and the show would be made without
    /// it. So is a result past a limit (more than [`MAX_TEXT_OVERLAYS`] text lines, [`MAX_TRACKS`]
    /// tracks, a text over [`MAX_OVERLAY_CHARS`]): it is refused, not cut.
    pub fn patched(&self, patch: &serde_json::Value) -> Result<Settings, String> {
        let mut base = serde_json::to_value(self).map_err(|e| e.to_string())?;
        let mut unknown = Vec::new();
        unknown_keys(&schema()?, patch, "", &mut unknown);
        if let Some((_, known)) = unknown.first() {
            let names: Vec<String> = unknown.iter().take(8).map(|(k, _)| format!("`{k}`")).collect();
            let more = unknown.len().saturating_sub(8);
            return Err(format!(
                "unknown slideshow setting {}{} (the settings there are: {})",
                names.join(", "),
                if more > 0 { format!(" and {more} more") } else { String::new() },
                known.join(", ")
            ));
        }
        merge(&mut base, patch);
        let loaded = Settings::load(&base)?;
        match loaded.cuts.first() {
            Some(cut) => Err(format!("{cut}: a request that passes a limit is refused, not cut")),
            None => Ok(loaded.settings),
        }
    }
}

/// A full settings value to check keys against: the defaults, with one text line (an empty list
/// shows no element to take the keys of one from). Every settable key must be in the serialised
/// form (no `skip_serializing_if`, no `Option` field in the settings types: a test checks).
fn schema() -> Result<serde_json::Value, String> {
    let mut schema = serde_json::to_value(Settings::default()).map_err(|e| e.to_string())?;
    if let Some(serde_json::Value::Array(texts)) = schema.pointer_mut("/overlays/texts")
        && texts.is_empty()
        && let Ok(t) = serde_json::to_value(TextOverlay::default())
    {
        texts.push(t);
    }
    Ok(schema)
}

/// The keys of `patch` that `schema` (a full settings value) has no key for, as (dotted path, the
/// keys known where it sits). A list of objects (the text lines) is checked element by element
/// against the schema's first element.
fn unknown_keys(schema: &serde_json::Value, patch: &serde_json::Value, path: &str, out: &mut Vec<(String, Vec<String>)>) {
    use serde_json::Value;
    match (schema, patch) {
        (Value::Object(s), Value::Object(p)) => {
            for (k, v) in p {
                let here = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                match s.get(k) {
                    Some(sv) => unknown_keys(sv, v, &here, out),
                    None => out.push((here, s.keys().cloned().collect())),
                }
            }
        }
        (Value::Array(s), Value::Array(p)) => {
            if let Some(proto @ Value::Object(_)) = s.first() {
                for (i, v) in p.iter().enumerate() {
                    unknown_keys(proto, v, &format!("{path}[{i}]"), out);
                }
            }
        }
        _ => {}
    }
}

/// The settings a request works with: `base`, or the template named `template` from `templates`
/// instead, with the changes `patch` (`slideshow.set`'s form) on top; sanitized. The one place a
/// request's template and settings are resolved: the app's `slideshow.export` and
/// `slideshow.renderSlide`, and the headless server's (with `builtin_templates()` and the default
/// settings), all call it, so they find the same template and report the same errors.
///
/// A template is found by its name, an exact match before a case-insensitive one. Two templates
/// of one name (in different folders) are an error naming the folders, not the first of them.
pub fn resolve_settings(
    base: &Settings,
    templates: &[Template],
    template: Option<&str>,
    patch: Option<&serde_json::Value>,
) -> Result<Settings, String> {
    let s = match template {
        Some(n) => find_template(templates, n)?.settings.clone(),
        None => base.clone(),
    };
    match patch {
        Some(p) => s.patched(p),
        None => Ok(s.sanitized()),
    }
}

/// A template name as it is stored and compared: control characters dropped, trimmed, cut to
/// [`MAX_NAME_CHARS`] characters, trimmed again. `None` when nothing is left (a blank name, or
/// only control characters, is no name). The one rule for every template name a command takes or
/// a file brings: saving, renaming, applying, importing, and the earlier settings' migration.
pub fn normalized_template_name(raw: &str) -> Option<String> {
    let n: String = raw.chars().filter(|c| !c.is_control()).collect::<String>().trim().chars().take(MAX_NAME_CHARS).collect();
    let n = n.trim();
    (!n.is_empty()).then(|| n.to_string())
}

/// Whether two template names are the same name: equal in any (ASCII) case. The one case rule for
/// every template lookup and every "is the name taken" check.
pub fn template_names_match(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Whether `name` is a template's name in `templates`, in any case, not counting the template
/// named `renaming` (which is being given the name: renaming `Trip` to `TRIP` is not a clash).
pub fn template_name_taken(templates: &[Template], name: &str, renaming: Option<&str>) -> bool {
    templates.iter().any(|t| template_names_match(&t.name, name) && !renaming.is_some_and(|r| template_names_match(&t.name, r)))
}

/// The template named `name` ([`normalized_template_name`] first): an exact match before a match in any
/// case ([`template_names_match`]). Two of the name (in different folders) are an error naming the
/// folders, not the first of them; none is an error. The one lookup every host calls.
pub fn find_template<'a>(templates: &'a [Template], name: &str) -> Result<&'a Template, String> {
    let name = normalized_template_name(name).ok_or("missing template name")?;
    for exact in [true, false] {
        let hits: Vec<&Template> = templates.iter().filter(|t| if exact { t.name == name } else { template_names_match(&t.name, &name) }).collect();
        match hits.as_slice() {
            [] => {}
            [one] => return Ok(one),
            many => {
                let folders: Vec<String> = many.iter().map(|t| t.folder.clone().unwrap_or_else(|| "no folder".into())).collect();
                return Err(format!("{} templates are named {name} (in {}): rename one", many.len(), folders.join(", ")));
            }
        }
    }
    Err(format!("no template named {name}"))
}

fn merge(base: &mut serde_json::Value, patch: &serde_json::Value) {
    match (base, patch) {
        (serde_json::Value::Object(b), serde_json::Value::Object(p)) => {
            for (k, v) in p {
                match b.get_mut(k) {
                    Some(slot) => merge(slot, v),
                    None => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, p) => *b = p.clone(),
    }
}

/// A named template.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Template {
    pub name: String,
    /// Template Browser folder; `None`: "User Templates".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    pub settings: Settings,
}

impl lcc_engine::template_folders::Foldered for Template {
    fn name(&self) -> &str {
        &self.name
    }
    fn folder(&self) -> Option<&str> {
        self.folder.as_deref()
    }
    fn set_folder(&mut self, folder: Option<String>) {
        self.folder = folder;
    }
}

/// A saved slideshow: a template plus its photos (a special collection).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SavedSlideshow {
    pub name: String,
    pub settings: Settings,
    pub photos: Vec<u64>,
}

/// Built-in templates (own designs).
pub fn builtin_templates() -> Vec<Template> {
    let default = Settings::default();
    let mut caption = default.clone();
    caption.overlays.rating = true;
    caption.overlays.texts = vec![TextOverlay { text: "{Caption}".into(), ..TextOverlay::default() }];
    let mut fill = default.clone();
    fill.options.zoom_to_fill = true;
    fill.options.shadow = false;
    fill.layout.margins = [0.0; 4];
    fill.backdrop.color = [0, 0, 0];
    let mut exif = default.clone();
    exif.backdrop.color = [12, 12, 12];
    exif.overlays.rating = true;
    exif.overlays.texts = vec![
        TextOverlay { text: "{Filename}".into(), anchor: Anchor::TopLeft, ..TextOverlay::default() },
        TextOverlay { text: "{Exposure} · {Aperture} · ISO {ISO} · {Focal}".into(), anchor: Anchor::Bottom, ..TextOverlay::default() },
        TextOverlay { text: "{Camera} · {Lens}".into(), anchor: Anchor::BottomLeft, size: 0.022, ..TextOverlay::default() },
    ];
    let mut wide = fill.clone();
    wide.layout.aspect = Aspect::Wide16x9;
    wide.playback.pan_zoom = true;
    wide.playback.fade_secs = 1.5;
    let mut simple = default.clone();
    simple.options.shadow = false;
    simple.backdrop.color = [0, 0, 0];
    simple.layout.margins = [0.03; 4];
    vec![
        Template { name: "Default".into(), folder: None, settings: default },
        Template { name: "Caption and Rating".into(), folder: None, settings: caption },
        Template { name: "Crop to Fill".into(), folder: None, settings: fill },
        Template { name: "Exif Metadata".into(), folder: None, settings: exif },
        Template { name: "Simple".into(), folder: None, settings: simple },
        Template { name: "Widescreen".into(), folder: None, settings: wide },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_numbers_are_clamped() {
        let s = Settings::from_json(&serde_json::json!({
            "playback": {"slideSecs": -5.0, "fadeSecs": 1e9},
            "layout": {"margins": [2.0, -1.0, 0.1, 0.1]},
        }))
        .unwrap();
        assert_eq!(s.playback.slide_secs, 0.1);
        assert_eq!(s.playback.fade_secs, 30.0);
        assert_eq!(s.layout.margins, [0.45, 0.0, 0.1, 0.1]);
    }

    #[test]
    fn patch_merges_nested_keys() {
        let s = Settings::default().patched(&serde_json::json!({"options": {"zoomToFill": true}})).unwrap();
        assert!(s.options.zoom_to_fill);
        assert_eq!(s.options.shadow, Settings::default().options.shadow);
        assert!(Settings::default().patched(&serde_json::json!({"playback": {"slideSecs": "x"}})).is_err());
    }

    /// A key that isn't a setting is an error naming it and what is there, at any depth and in a
    /// text line; every real key is accepted (the serialized settings patch themselves).
    #[test]
    fn a_patch_with_an_unknown_key_is_refused() {
        let s = Settings::default();
        for (patch, named) in [
            (serde_json::json!({"playback": {"slideDuration": 3}}), "`playback.slideDuration`"),
            (serde_json::json!({"layout": {"marginLeft": 0.1}}), "`layout.marginLeft`"),
            (serde_json::json!({"titel": {}}), "`titel`"),
            (serde_json::json!({"titles": {"intro": {"txt": "x"}}}), "`titles.intro.txt`"),
            (serde_json::json!({"overlays": {"texts": [{"text": "a"}, {"colour": [1, 2, 3]}]}}), "`overlays.texts[1].colour`"),
        ] {
            let e = s.patched(&patch).unwrap_err();
            assert!(e.contains("unknown slideshow setting") && e.contains(named), "{patch}: {e}");
        }
        let e = s.patched(&serde_json::json!({"playback": {"slideDuration": 3}})).unwrap_err();
        assert!(e.contains("slideSecs") && e.contains("fadeSecs"), "it lists the keys there: {e}");
        // every key the settings have is accepted, and so is a list of text lines
        let mut full = s.clone();
        full.overlays.texts = vec![TextOverlay::default()];
        let all = serde_json::to_value(&full).unwrap();
        assert_eq!(s.patched(&all).unwrap(), full);
        let one = s.patched(&serde_json::json!({"overlays": {"texts": [{"text": "a", "size": 0.1}]}})).unwrap();
        assert_eq!(one.overlays.texts.len(), 1);
        // loading stored settings stays forgiving
        assert!(Settings::from_json(&serde_json::json!({"playback": {"slideDuration": 3}, "fromTheFuture": 1})).is_ok());
    }

    fn lines(n: usize) -> Vec<TextOverlay> {
        (0..n).map(|i| TextOverlay { text: format!("t{i}"), ..TextOverlay::default() }).collect()
    }

    /// The lists and texts have limits, held at, below and above each one, and what is cut is
    /// reported (it used to be cut without a word).
    #[test]
    fn the_limits_hold_at_below_and_above_and_say_what_they_cut() {
        for (n, dropped) in [(MAX_TEXT_OVERLAYS - 1, 0), (MAX_TEXT_OVERLAYS, 0), (MAX_TEXT_OVERLAYS + 1, 1), (MAX_TEXT_OVERLAYS + 20, 20)] {
            let mut s = Settings::default();
            s.overlays.texts = lines(n);
            let (s, cuts) = s.sanitized_noted();
            assert_eq!(s.overlays.texts.len(), n.min(MAX_TEXT_OVERLAYS), "{n}");
            assert_eq!(cuts, if dropped == 0 { vec![] } else { vec![Cut::TextLines { dropped }] }, "{n}");
        }
        for (n, dropped) in [(MAX_TRACKS - 1, 0), (MAX_TRACKS, 0), (MAX_TRACKS + 1, 1), (MAX_TRACKS + 9, 9)] {
            let mut s = Settings::default();
            s.music.tracks = (0..n).map(|i| format!("/m/{i}.wav")).collect();
            let (s, cuts) = s.sanitized_noted();
            assert_eq!(s.music.tracks.len(), n.min(MAX_TRACKS), "{n}");
            assert_eq!(cuts, if dropped == 0 { vec![] } else { vec![Cut::Tracks { dropped }] }, "{n}");
        }
        // texts: a text line, the plate, the watermark and both title screens; counted by characters
        for (len, cut) in [(MAX_OVERLAY_CHARS - 1, false), (MAX_OVERLAY_CHARS, false), (MAX_OVERLAY_CHARS + 1, true)] {
            let long = "é".repeat(len);
            let mut s = Settings::default();
            s.overlays.texts = vec![TextOverlay { text: long.clone(), ..TextOverlay::default() }];
            s.overlays.plate_text = long.clone();
            s.overlays.watermark = long.clone();
            s.titles.intro.text = long.clone();
            s.titles.ending.text = long;
            let (s, cuts) = s.sanitized_noted();
            assert_eq!(cuts, if cut { vec![Cut::LongTexts { count: 5 }] } else { vec![] }, "{len}");
            for t in [&s.overlays.texts[0].text, &s.overlays.plate_text, &s.overlays.watermark, &s.titles.intro.text, &s.titles.ending.text] {
                assert_eq!(t.chars().count(), len.min(MAX_OVERLAY_CHARS), "{len}");
            }
        }
        for c in [Cut::TextLines { dropped: 3 }, Cut::Tracks { dropped: 3 }, Cut::LongTexts { count: 3 }] {
            assert!(c.to_string().contains('3'), "{c}");
        }
    }

    /// One convention for a key that isn't a setting or a limit that is passed: a request is
    /// refused, stored or file settings are kept and the loss is reported.
    #[test]
    fn requests_are_refused_and_stored_settings_keep_what_they_can_and_say_what_they_dropped() {
        let s = Settings::default();
        // a request over a limit is refused (nothing cut), at the limit it is taken
        let at = serde_json::json!({"overlays": {"texts": lines(MAX_TEXT_OVERLAYS)}});
        assert_eq!(s.patched(&at).unwrap().overlays.texts.len(), MAX_TEXT_OVERLAYS);
        let over = serde_json::json!({"overlays": {"texts": lines(MAX_TEXT_OVERLAYS + 1)}});
        let e = s.patched(&over).unwrap_err();
        assert!(e.contains("1 text lines") && e.contains("refused"), "{e}");
        let tracks: Vec<String> = (0..=MAX_TRACKS).map(|i| format!("/m/{i}")).collect();
        assert!(s.patched(&serde_json::json!({"music": {"tracks": tracks}})).unwrap_err().contains("music tracks"));
        let long = "x".repeat(MAX_OVERLAY_CHARS + 1);
        assert!(s.patched(&serde_json::json!({"overlays": {"watermark": long}})).unwrap_err().contains("longer than"));
        assert!(s.patched(&serde_json::json!({"overlays": {"watermark": "x".repeat(MAX_OVERLAY_CHARS)}})).is_ok());

        // the same unknown key: refused in a request, kept-and-reported in stored settings
        let doc = serde_json::json!({"playback": {"slideSecs": 7.0, "slideDuration": 3}, "fromTheFuture": 1, "overlays": {"texts": lines(MAX_TEXT_OVERLAYS + 2)}});
        assert!(s.patched(&doc).is_err());
        let l = Settings::load(&doc).unwrap();
        assert_eq!(l.settings.playback.slide_secs, 7.0);
        assert_eq!(l.settings.overlays.texts.len(), MAX_TEXT_OVERLAYS);
        assert_eq!(l.cuts, vec![Cut::TextLines { dropped: 2 }]);
        let mut ignored = l.ignored.clone();
        ignored.sort();
        assert_eq!(ignored, ["fromTheFuture", "playback.slideDuration"]);
        assert_eq!(Settings::from_json(&doc).unwrap(), l.settings);
        // a clean document reports nothing
        let l = Settings::load(&serde_json::to_value(&s).unwrap()).unwrap();
        assert!((l.cuts.is_empty(), l.ignored.is_empty()) == (true, true), "{l:?}");
    }

    /// `patched` checks keys against the serialised settings, so every key a caller can set must be
    /// in the serialised form: a `skip_serializing_if`, an `Option` field (`: Option<`) or a `flatten` in the
    /// settings types would make a valid key refused. This reads the types' own source to catch one
    /// being added (fix it by giving the key a default in the schema, or this test by reasoning why).
    #[test]
    fn a_show_saved_without_a_rules_number_keeps_the_earlier_rules() {
        use lcc_layout::tokens::TextCodes;
        assert_eq!(Settings::default().text_codes, TextCodes::CURRENT);
        let old = Settings::from_json(&serde_json::json!({})).unwrap();
        assert_eq!(old.text_codes, TextCodes::EARLIER);
        assert_eq!(serde_json::from_value::<Settings>(serde_json::json!({})).unwrap().text_codes, TextCodes::EARLIER);
        assert_eq!(old.patched(&serde_json::json!({"options": {"zoomToFill": true}})).unwrap().text_codes, TextCodes::EARLIER);
        assert_eq!(old.patched(&serde_json::json!({"textCodes": 2})).unwrap().text_codes, TextCodes::CURRENT);
        assert_eq!(Settings::default().patched(&serde_json::json!({})).unwrap().text_codes, TextCodes::CURRENT);
    }

    #[test]
    fn the_settings_types_serialise_every_settable_key() {
        let src = include_str!("settings.rs");
        let types =
            src.split_once("pub struct Settings {").and_then(|(_, rest)| rest.split_once("pub enum Cut {")).map(|(t, _)| t).unwrap_or_default();
        assert!(types.len() > 2000, "the settings types were found");
        for banned in ["skip_serializing", ": Option<", "flatten", "alias", "skip_deserializing", "#[serde(skip)]"] {
            assert!(!types.contains(banned), "`{banned}` in the settings types: `patched`'s key check would refuse a valid key");
        }
        // and the whole serialised settings, with a text line, patch themselves
        let mut full = Settings::default();
        full.overlays.texts = lines(2);
        assert_eq!(Settings::default().patched(&serde_json::to_value(&full).unwrap()).unwrap(), full);
    }

    /// One rule makes a template name; one case rule compares it.
    #[test]
    fn a_template_name_is_normalised_one_way_and_compared_in_any_case() {
        assert_eq!(normalized_template_name("  Trip \n").as_deref(), Some("Trip"));
        assert_eq!(normalized_template_name("a\u{7}b\tc").as_deref(), Some("abc"), "control characters go, not become spaces");
        for none in ["", "   ", "\n\t", "\u{0}\u{7}"] {
            assert_eq!(normalized_template_name(none), None, "{none:?}");
        }
        let (at, over) = ("n".repeat(MAX_NAME_CHARS), "n".repeat(MAX_NAME_CHARS + 1));
        assert_eq!(normalized_template_name(&at).as_deref(), Some(at.as_str()));
        assert_eq!(normalized_template_name(&over).as_deref(), Some(at.as_str()), "cut to the limit");
        // the blanks a cut leaves at the end go too
        let spaced = format!("{} b", "n".repeat(MAX_NAME_CHARS - 1));
        assert_eq!(normalized_template_name(&spaced).map(|n| n.chars().count()), Some(MAX_NAME_CHARS - 1));
        assert_eq!(
            normalized_template_name("é".repeat(MAX_NAME_CHARS + 5).as_str()).map(|n| n.chars().count()),
            Some(MAX_NAME_CHARS),
            "characters, not bytes"
        );
        assert!(template_names_match("Trip", "tRIP") && !template_names_match("Trip", "Trip2"));
        assert!(!template_names_match("Été", "été"), "ASCII case only: pinned");

        let ts = vec![named("Trip", None, 1.0), named("Other", Some("A"), 2.0)];
        assert!(template_name_taken(&ts, "TRIP", None));
        assert!(!template_name_taken(&ts, "TRIP", Some("trip")), "renaming a template to its own name in another case is no clash");
        assert!(template_name_taken(&ts, "trip", Some("Other")), "but taking another one's is");
        assert!(!template_name_taken(&ts, "Nope", None));
        // lookups normalise the name they are given
        assert_eq!(find_template(&ts, "  trip\n").map(|t| t.name.as_str()), Ok("Trip"));
        assert_eq!(find_template(&ts, " \n").unwrap_err(), "missing template name");
        assert_eq!(find_template(&ts, "Nope").unwrap_err(), "no template named Nope");
    }

    fn named(name: &str, folder: Option<&str>, secs: f32) -> Template {
        let mut t = Template { name: name.into(), folder: folder.map(str::to_string), ..Template::default() };
        t.settings.playback.slide_secs = secs;
        t
    }

    #[test]
    fn a_template_is_found_by_exact_name_then_any_case_and_a_clash_is_an_error() {
        let base = Settings::default();
        let ts = vec![
            named("Trip", None, 1.0),
            named("trip", None, 2.0),
            named("Solo", Some("A"), 3.0),
            named("Pair", Some("A"), 4.0),
            named("Pair", Some("B"), 5.0),
        ];
        let secs = |n: &str| resolve_settings(&base, &ts, Some(n), None).map(|s| s.playback.slide_secs);
        assert_eq!(secs("Trip"), Ok(1.0), "an exact match first");
        assert_eq!(secs("trip"), Ok(2.0));
        assert_eq!(secs("SOLO"), Ok(3.0), "any case when nothing is exact");
        let e = secs("Pair").unwrap_err();
        assert!(e.contains("2 templates are named Pair") && e.contains("A, B"), "{e}");
        assert_eq!(secs("TRIP").unwrap_err(), "2 templates are named TRIP (in no folder, no folder): rename one");
        assert_eq!(secs("Nope").unwrap_err(), "no template named Nope");
        // no template: the base; with changes on top of either; the result is sanitized
        assert_eq!(resolve_settings(&base, &ts, None, None).unwrap(), base);
        let patch = serde_json::json!({"playback": {"fadeSecs": 2.5}});
        let s = resolve_settings(&base, &ts, Some("Solo"), Some(&patch)).unwrap();
        assert_eq!((s.playback.slide_secs, s.playback.fade_secs), (3.0, 2.5));
        let mut wild = base.clone();
        wild.playback.slide_secs = -9.0;
        assert_eq!(resolve_settings(&wild, &ts, None, None).unwrap().playback.slide_secs, 0.1);
        assert!(resolve_settings(&base, &ts, None, Some(&serde_json::json!({"nope": 1}))).is_err());
    }
}
