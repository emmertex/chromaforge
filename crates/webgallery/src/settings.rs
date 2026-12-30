//! The Web module's settings: one value per panel control. Everything defaults, and
//! [`GallerySettings::sanitized`] clamps every number, so a hand-edited saved gallery or agent
//! arguments can't produce a broken site.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Template {
    /// Aspect-preserving thumbnail rows; click opens the viewer.
    #[default]
    Grid,
    /// Square-cropped cells in a fixed column count.
    Square,
    /// Filmstrip below one large image.
    Track,
    /// One photo per page with previous / next.
    Single,
}

impl Template {
    pub const ALL: [Template; 4] = [Template::Grid, Template::Square, Template::Track, Template::Single];

    pub fn key(self) -> &'static str {
        match self {
            Template::Grid => "grid",
            Template::Square => "square",
            Template::Track => "track",
            Template::Single => "single",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Template::Grid => "Grid",
            Template::Square => "Square grid",
            Template::Track => "Track",
            Template::Single => "Single image",
        }
    }

    pub fn parse(s: &str) -> Option<Template> {
        Template::ALL.into_iter().find(|t| t.key().eq_ignore_ascii_case(s))
    }
}

/// Site Info panel.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SiteInfo {
    pub title: String,
    pub collection_title: String,
    pub description: String,
    pub contact: String,
    /// Web address (`https://…`) or mail address (`mailto:` added for a bare one).
    pub link: String,
}

/// Colour Palette panel (`#rrggbb` strings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Palette {
    pub background: String,
    pub text: String,
    pub detail_text: String,
    pub cell: String,
    pub cell_hover: String,
    pub border: String,
    pub accent: String,
}

impl Default for Palette {
    fn default() -> Self {
        Palette {
            background: "#1e1e1e".into(),
            text: "#e6e6e6".into(),
            detail_text: "#a0a0a0".into(),
            cell: "#2a2a2a".into(),
            cell_hover: "#3a3a3a".into(),
            border: "#555555".into(),
            accent: "#6ea8fe".into(),
        }
    }
}

impl Palette {
    /// Every colour that isn't `#rgb`/`#rrggbb` replaced by the default.
    pub fn sanitized(&self) -> Palette {
        let d = Palette::default();
        let fix = |v: &str, def: &str| normalize_color(v).unwrap_or_else(|| def.to_string());
        Palette {
            background: fix(&self.background, &d.background),
            text: fix(&self.text, &d.text),
            detail_text: fix(&self.detail_text, &d.detail_text),
            cell: fix(&self.cell, &d.cell),
            cell_hover: fix(&self.cell_hover, &d.cell_hover),
            border: fix(&self.border, &d.border),
            accent: fix(&self.accent, &d.accent),
        }
    }
}

/// `#rgb`/`#rrggbb` (a `#` is optional) as lower-case `#rrggbb`.
pub fn normalize_color(s: &str) -> Option<String> {
    let h = s.trim().trim_start_matches('#');
    if !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match h.len() {
        6 => Some(format!("#{}", h.to_ascii_lowercase())),
        3 => Some(format!("#{}", h.chars().flat_map(|c| [c, c]).collect::<String>().to_ascii_lowercase())),
        _ => None,
    }
}

/// `#rrggbb` as bytes; black for anything else.
pub fn color_rgb(s: &str) -> [u8; 3] {
    let Some(n) = normalize_color(s) else { return [0, 0, 0] };
    let byte = |i: usize| n.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok()).unwrap_or(0);
    [byte(1), byte(3), byte(5)]
}

/// Appearance panel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Appearance {
    /// Square-grid columns (2–10).
    pub columns: u32,
    /// Thumbnail edge, CSS px (80–400).
    pub thumb_size: u32,
    pub cell_numbers: bool,
    pub photo_borders: bool,
    /// Border width, CSS px (0–20).
    pub border_width: u32,
    /// Viewer image long edge, CSS px (300–4096).
    pub image_page_size: u32,
    /// Show title/caption under thumbnails too.
    pub thumb_captions: bool,
}

impl Default for Appearance {
    fn default() -> Self {
        Appearance {
            columns: 4,
            thumb_size: 200,
            cell_numbers: false,
            photo_borders: true,
            border_width: 1,
            image_page_size: 1200,
            thumb_captions: false,
        }
    }
}

/// Image Info panel: caption templates (see [`crate::tokens`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImageInfo {
    pub title: String,
    pub caption: String,
}

impl Default for ImageInfo {
    fn default() -> Self {
        ImageInfo { title: "{title}".into(), caption: "{caption}".into() }
    }
}

/// Which metadata the gallery's JPEGs keep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MetadataMode {
    All,
    #[default]
    CopyrightOnly,
}

/// Output Settings panel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Output {
    /// Large-image long edge, px (300–4096).
    pub large_size: u32,
    /// JPEG quality (1–100).
    pub quality: u8,
    pub metadata: MetadataMode,
    /// Drawn into the large images; empty = none.
    pub watermark: String,
    /// Output sharpening for screen.
    pub sharpen: bool,
}

impl Default for Output {
    fn default() -> Self {
        Output { large_size: 1600, quality: 80, metadata: MetadataMode::CopyrightOnly, watermark: String::new(), sharpen: true }
    }
}

/// Everything one gallery is; a saved gallery is this, serialised.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GallerySettings {
    pub template: Template,
    pub site: SiteInfo,
    pub palette: Palette,
    pub appearance: Appearance,
    pub image_info: ImageInfo,
    pub output: Output,
    /// The rules the Image Info codes follow; a gallery saved without it keeps the earlier ones ([`crate::tokens`]).
    #[serde(default = "lcc_meta::TextCodes::earlier")]
    pub text_codes: lcc_meta::TextCodes,
}

impl GallerySettings {
    /// Numbers clamped, colours validated.
    pub fn sanitized(&self) -> GallerySettings {
        let mut s = self.clone();
        let a = &mut s.appearance;
        a.columns = a.columns.clamp(2, 10);
        a.thumb_size = a.thumb_size.clamp(80, 400);
        a.border_width = a.border_width.min(20);
        a.image_page_size = a.image_page_size.clamp(300, 4096);
        s.output.large_size = s.output.large_size.clamp(300, 4096);
        s.output.quality = s.output.quality.clamp(1, 100);
        s.palette = s.palette.sanitized();
        s
    }

    /// Unknown fields are ignored; missing ones take defaults.
    pub fn from_json(v: &serde_json::Value) -> Result<GallerySettings, String> {
        serde_json::from_value::<GallerySettings>(v.clone()).map(|s| s.sanitized()).map_err(|e| format!("invalid web gallery settings: {e}"))
    }

    /// A saved gallery's settings: what `v` lacks takes the defaults, except the text-code rules, which stay the
    /// earlier ones. A damaged one reads as those defaults.
    pub fn saved(v: &serde_json::Value) -> GallerySettings {
        let base = GallerySettings { text_codes: lcc_meta::TextCodes::EARLIER, ..GallerySettings::default() };
        base.merged(v).unwrap_or(base)
    }

    /// Merges a partial JSON object in (nested objects merge key by key).
    pub fn merged(&self, patch: &serde_json::Value) -> Result<GallerySettings, String> {
        let mut base = serde_json::to_value(self).map_err(|e| e.to_string())?;
        merge(&mut base, patch, 0);
        GallerySettings::from_json(&base)
    }
}

/// An SFTP server preset; the password lives in the keychain, never here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Server {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Remote folder the site goes into (created when missing).
    pub path: String,
    /// Private key file; empty = password authentication.
    pub key_file: String,
    /// Host key fingerprint (`SHA256:…`), pinned on first connection.
    pub known_fingerprint: String,
}

fn merge(base: &mut serde_json::Value, patch: &serde_json::Value, depth: usize) {
    match (base, patch) {
        (serde_json::Value::Object(b), serde_json::Value::Object(p)) if depth < 8 => {
            for (k, v) in p {
                match b.get_mut(k) {
                    Some(slot) => merge(slot, v, depth + 1),
                    None => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, p) => *b = p.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Settings that don't say which text-code rules they follow were saved before there were two.
    #[test]
    fn settings_without_a_rules_number_keep_the_earlier_rules() {
        use lcc_meta::TextCodes;
        let empty = serde_json::json!({});
        assert_eq!(GallerySettings::default().text_codes, TextCodes::CURRENT);
        assert_eq!(GallerySettings::from_json(&empty).unwrap().text_codes, TextCodes::EARLIER);
        assert_eq!(GallerySettings::saved(&empty).text_codes, TextCodes::EARLIER);
        // damaged: the defaults, still by the earlier rules
        assert_eq!(GallerySettings::saved(&serde_json::json!({"template": 7})).text_codes, TextCodes::EARLIER);
        assert_eq!(GallerySettings::saved(&serde_json::json!({"textCodes": 2})).text_codes, TextCodes::CURRENT);
        // a script's partial settings over new ones stay new
        assert_eq!(GallerySettings::default().merged(&empty).unwrap().text_codes, TextCodes::CURRENT);
    }

    #[test]
    fn settings_normalise_clamp_and_merge() {
        // colours normalise or fall back
        {
            assert_eq!(normalize_color("#ABC").as_deref(), Some("#aabbcc"));
            assert_eq!(normalize_color("102030").as_deref(), Some("#102030"));
            assert_eq!(normalize_color("red"), None);
            assert_eq!(normalize_color("#12345"), None);
            assert_eq!(color_rgb("#ff8000"), [255, 128, 0]);
            let p = Palette { background: "nope\"><script>".into(), ..Palette::default() }.sanitized();
            assert_eq!(p.background, Palette::default().background);
        }
        // hostile numbers are clamped
        {
            let s = GallerySettings::from_json(&json!({"appearance": {"columns": 0, "thumbSize": 99999}, "output": {"quality": 0, "largeSize": 1}}))
                .unwrap();
            assert_eq!(s.appearance.columns, 2);
            assert_eq!(s.appearance.thumb_size, 400);
            assert_eq!(s.output.quality, 1);
            assert_eq!(s.output.large_size, 300);
            assert!(GallerySettings::from_json(&json!({"appearance": {"columns": -3}})).is_err());
        }
        // merge patches nested fields
        {
            let s = GallerySettings::default().merged(&json!({"site": {"title": "Trip"}, "template": "track"})).unwrap();
            assert_eq!(s.site.title, "Trip");
            assert_eq!(s.template, Template::Track);
            assert_eq!(s.palette, Palette::default());
            let back: GallerySettings = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
            assert_eq!(back, s);
        }
    }
}
