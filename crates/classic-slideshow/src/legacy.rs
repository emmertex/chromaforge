//! Reading what the retired slideshow settings left behind (#2065): the four library preferences
//! (`slideshow`, `slideLayout`, `slideOverlays`, `slideTitles` in a library's `prefs.json` or the
//! app store's `shared.json`) and the template files of `<settings>/slideshow-templates/`.
//!
//! Everything is read as loose JSON: a key that is missing, of the wrong type or out of range
//! keeps this crate's default, and the result goes through [`Settings::sanitized`]. Nothing here
//! writes or deletes the old files. What has no counterpart in the Slideshow module is dropped:
//! overlay offsets, identity plate images, watermark styling, per-screen title durations.
//!
//! Sources: own design; the old formats were read from this repository's history (the settings
//! they stored), not copied.

use std::path::Path;

use serde_json::Value;

use crate::settings::{Anchor, Aspect, Settings, Template, TextOverlay, TitleScreen};

/// The format tag the old template files carry.
pub const TEMPLATE_FORMAT: &str = lcc_engine::legacy::SLIDESHOW_TEMPLATE_FORMAT;
/// Largest template file read (bytes).
pub const MAX_FILE: u64 = 256 * 1024;
/// Most template files read from one folder.
pub const MAX_FILES: usize = 1000;
/// Directory entries looked at before giving up on a huge folder.
const MAX_SCAN: usize = 20_000;
/// Longest template name kept (characters).
const NAME_MAX: usize = 80;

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

fn flag(o: &Value, k: &str) -> Option<bool> {
    o.get(k).and_then(Value::as_bool)
}

fn text(o: &Value, k: &str) -> Option<String> {
    o.get(k).and_then(Value::as_str).map(|s| s.chars().take(2000).collect())
}

/// `"#rrggbb"` or `[r, g, b]` (0–255).
fn color(o: &Value, k: &str) -> Option<[u8; 3]> {
    match o.get(k)? {
        Value::String(s) => {
            let h = s.trim().strip_prefix('#').unwrap_or(s.trim());
            if h.len() != 6 || !h.is_ascii() {
                return None;
            }
            let byte = |i: usize| h.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok());
            Some([byte(0)?, byte(2)?, byte(4)?])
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

fn relative_to_photo(o: &Value) -> bool {
    let v = o.get("relativeTo").or_else(|| o.get("place").and_then(|p| p.get("relativeTo")));
    v.and_then(Value::as_str) == Some("photo")
}

/// The old lower-case tokens, as the module's.
pub fn convert_tokens(template: &str) -> String {
    const MAP: &[(&str, &str)] = &[
        ("file", "Filename"),
        ("name", "Filename"),
        ("title", "Title"),
        ("caption", "Caption"),
        ("date", "Date"),
        ("exposure", "Exposure"),
        ("shutter", "Exposure"),
        ("aperture", "Aperture"),
        ("focal", "Focal"),
        ("iso", "ISO"),
        ("camera", "Camera"),
        ("lens", "Lens"),
        ("rating", "Rating"),
        ("creator", "Creator"),
        ("copyright", "Copyright"),
    ];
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
        // `{date:%d.%m.%Y}` had a format; the module's {Date} has its own
        let base = name.split(':').next().unwrap_or_default();
        match MAP.iter().find(|(old, _)| *old == base) {
            Some((_, new)) => {
                out.push('{');
                out.push_str(new);
                out.push('}');
            }
            None => {
                out.push('{');
                out.push_str(name);
                out.push('}');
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
    // the old duration ran from one fade's start to the next one's; the module holds between fades
    if let Some(d) = num(p, "slideDuration") {
        pb.slide_secs = (d - fade.unwrap_or(0.0).max(0.0)).max(0.1);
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
fn layout(s: &mut Settings, l: &Value, photo_file: &dyn Fn(u64) -> Option<String>) {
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
    if let Some(file) = l.get("backgroundImage").and_then(Value::as_u64).and_then(photo_file) {
        b.image = file;
    }
    if let Some(v) = num(l, "backgroundOpacity") {
        b.image_opacity = v;
    }
}

fn overlays(s: &mut Settings, o: &Value) {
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
    }
    if let Some(list) = o.get("texts").and_then(Value::as_array) {
        v.texts = list
            .iter()
            .filter(|t| t.is_object())
            .take(32)
            .map(|t| {
                let d = TextOverlay::default();
                let shadow = match t.get("shadow") {
                    Some(Value::Bool(b)) => *b,
                    Some(sh @ Value::Object(_)) => flag(sh, "on").unwrap_or(d.shadow),
                    _ => d.shadow,
                };
                TextOverlay {
                    text: text(t, "text").map_or(d.text.clone(), |x| convert_tokens(&x)),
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
    let mark = match o.get("watermark") {
        Some(Value::String(t)) => Some(t.clone()),
        Some(w @ Value::Object(_)) => text(w, "text"),
        _ => None,
    };
    if shown && let Some(m) = mark.filter(|m| !m.trim().is_empty()) {
        v.watermark = convert_tokens(&m);
    }
}

fn screen(dst: &mut TitleScreen, t: &Value) {
    if let Some(b) = flag(t, "enabled") {
        dst.enabled = b;
    }
    if let Some(c) = color(t, "color") {
        dst.color = c;
    }
    let content = t.get("content").and_then(Value::as_str).unwrap_or("identityPlate");
    dst.plate = content == "identityPlate";
    dst.text = if content == "text" { text(t, "text").unwrap_or_default() } else { String::new() };
    if (content == "text" || flag(t, "overrideColor") == Some(true))
        && let Some(c) = color(t, "textColor")
    {
        dst.text_color = c;
    }
    if let Some(x) = num(t, "scale") {
        dst.size = x;
    }
}

fn titles(s: &mut Settings, t: &Value) {
    if let Some(i) = t.get("intro").filter(|v| v.is_object()) {
        screen(&mut s.titles.intro, i);
    }
    if let Some(e) = t.get("ending").filter(|v| v.is_object()) {
        screen(&mut s.titles.ending, e);
    }
}

/// The module's settings closest to the old ones (unknowns kept at the defaults).
pub fn settings_from(old: &OldSections<'_>, photo_file: &dyn Fn(u64) -> Option<String>) -> Settings {
    let mut s = Settings::default();
    if let Some(p) = old.playback.filter(|v| v.is_object()) {
        playback(&mut s, p);
    }
    if let Some(l) = old.layout.filter(|v| v.is_object()) {
        layout(&mut s, l, photo_file);
    }
    if let Some(o) = old.overlays.filter(|v| v.is_object()) {
        overlays(&mut s, o);
    }
    if let Some(t) = old.titles.filter(|v| v.is_object()) {
        titles(&mut s, t);
    }
    s.sanitized()
}

fn clean_name(name: &str) -> Option<String> {
    let n: String = name.trim().chars().filter(|c| !c.is_control()).take(NAME_MAX).collect();
    let n = n.trim().to_string();
    (!n.is_empty()).then_some(n)
}

/// A template document: the module's own (`{name, folder?, settings}`, as Export Template
/// writes it) or an old one (`{format, version, name, playback, layout, overlays, titles}`).
pub fn template_from_doc(doc: &Value) -> Result<Template, String> {
    let Some(o) = doc.as_object() else { return Err("not a slideshow template (not a JSON object)".into()) };
    let name = o.get("name").and_then(Value::as_str).and_then(clean_name).ok_or("the template has no name")?;
    if let Some(f) = o.get("format") {
        if f.as_str() != Some(TEMPLATE_FORMAT) {
            return Err(format!("not a slideshow template (format {f})"));
        }
        if o.get("version").and_then(Value::as_u64).is_some_and(|v| v > 1) {
            return Err("made by a newer version (template version above 1)".into());
        }
        let old = OldSections { playback: o.get("playback"), layout: o.get("layout"), overlays: o.get("overlays"), titles: o.get("titles") };
        return Ok(Template { name, folder: None, settings: settings_from(&old, &|_| None) });
    }
    let settings = o.get("settings").ok_or("not a slideshow template (no settings)")?;
    let settings = Settings::from_json(settings)?;
    let folder = o.get("folder").and_then(Value::as_str).and_then(clean_name);
    Ok(Template { name, folder, settings })
}

/// Read one template file (at most [`MAX_FILE`] bytes).
pub fn read_template(path: &Path) -> Result<Template, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{}: not a file", path.display()));
    }
    if meta.len() > MAX_FILE {
        return Err(format!("{}: larger than {} KB", path.display(), MAX_FILE / 1024));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let doc: Value = serde_json::from_slice(&bytes).map_err(|e| format!("{}: not JSON ({e})", path.display()))?;
    template_from_doc(&doc).map_err(|e| format!("{}: {e}", path.display()))
}

/// Every old template file in `dir` (`*.json`, by file name; at most [`MAX_FILES`]), and why
/// the others were skipped. A missing folder is no templates and no problem.
pub fn read_template_folder(dir: &Path) -> (Vec<Template>, Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return (Vec::new(), Vec::new()) };
    let mut files: Vec<std::path::PathBuf> =
        entries.take(MAX_SCAN).flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json"))).collect();
    files.sort();
    let mut problems = Vec::new();
    if files.len() > MAX_FILES {
        problems.push(format!("{}: only the first {MAX_FILES} templates were read", dir.display()));
        files.truncate(MAX_FILES);
    }
    let mut out = Vec::new();
    for f in files {
        match read_template(&f) {
            Ok(t) => out.push(t),
            Err(e) => problems.push(e),
        }
    }
    (out, problems)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn old_preferences_carry_over_where_they_map() {
        let playback =
            json!({"slideDuration": 6.0, "fadeDuration": 1.5, "fadeColor": "#102030", "randomOrder": true, "repeat": false, "manual": true});
        let layout = json!({"marginLeft": 0.16, "marginTop": 0.1, "aspect": "16:9", "zoomToFill": true, "strokeBorder": true,
            "strokeColor": [1, 2, 3], "backdropColor": "#ff0000", "colorWash": true, "backgroundImage": 7, "backgroundOpacity": 0.25});
        let overlays = json!({"identityPlate": {"enabled": true, "text": "Me", "place": {"anchor": "topRight"}},
            "ratingStars": {"enabled": true}, "texts": [{"text": "{file} · {date:%Y}", "relativeTo": "photo", "shadow": {"on": false}}],
            "showWatermark": true, "watermark": {"text": "© {creator}"}});
        let titles = json!({"intro": {"enabled": true, "content": "text", "text": "Hello", "textColor": "#00ff00", "scale": 0.1}});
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
            let out = settings_from(&old, &|_| Some("x".into()));
            assert_eq!(out.clone().sanitized(), out, "the result is always in range");
            let _ = template_from_doc(&v);
            let _ = convert_tokens(s);
        });
    }

    #[test]
    fn a_template_folder_reads_what_it_can_and_says_what_it_skipped() {
        let dir = std::env::temp_dir().join(format!("lcc-slideshow-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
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
}
