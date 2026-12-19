//! Metadata filter column values & `FacetPick` matching (#218, #777).

use serde::{Deserialize, Serialize};

use crate::{Catalog, Flag, MediaKind, Photo};

/// Metadata column fields in menu order.
pub const FIELDS: [&str; 26] = [
    "camera",
    "lens",
    "keyword",
    "person",
    "faces",
    "label",
    "flag",
    "rating",
    "kind",
    "year",
    "iso",
    "focal",
    "aperture",
    "shutter",
    "format",
    "title",
    "headline",
    "caption",
    "creator",
    "copyright",
    "location",
    "city",
    "country",
    "aspect",
    "preset",
    "ai",
];

pub fn is_field(field: &str) -> bool {
    FIELDS.contains(&field)
}

pub fn all_fields() -> impl Iterator<Item = &'static str> {
    FIELDS.into_iter()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct FacetPick {
    pub field: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub none: bool,
}

impl FacetPick {
    pub fn is_empty(&self) -> bool {
        self.values.is_empty() && !self.none
    }

    pub fn matches(&self, p: &Photo, cat: &Catalog) -> bool {
        if self.is_empty() {
            return true;
        }
        let have = pick_tokens(p, cat, &self.field);
        (self.none && have.is_empty()) || have.iter().any(|h| self.values.iter().any(|v| v.eq_ignore_ascii_case(h)))
    }
}

/// Like `values()`, plus date prefixes (`YYYY`, `YYYY-MM`, `YYYY-MM-DD`) and merged kinds (`hdr`, `panorama`, etc.).
fn pick_tokens(p: &Photo, cat: &Catalog, field: &str) -> Vec<String> {
    match field {
        "year" => {
            let Some(c) = p.captured.as_deref().filter(|c| !c.trim().is_empty()) else { return Vec::new() };
            let start = crate::dates::capture_start(c);
            [4, 7, 10].into_iter().filter_map(|n| start.get(..n)).map(str::to_string).collect()
        }
        "kind" => {
            let mut v = values(p, cat, field);
            v.extend(crate::query::merged_kind(&p.file_name).map(str::to_string));
            v
        }
        _ => values(p, cat, field),
    }
}

pub fn flag_name(f: Flag) -> &'static str {
    match f {
        Flag::Pick => "pick",
        Flag::Reject => "reject",
        Flag::None => "none",
    }
}

pub fn kind_name(k: MediaKind) -> &'static str {
    match k {
        MediaKind::Image => "image",
        MediaKind::Raw => "raw",
        MediaKind::Video => "video",
    }
}

pub fn values(p: &Photo, cat: &Catalog, field: &str) -> Vec<String> {
    let text = |t: &str| if t.trim().is_empty() { Vec::new() } else { vec![t.trim().to_string()] };
    match field {
        "camera" => text(&p.meta.camera),
        "lens" => text(&p.meta.lens),
        "keyword" => p.meta.keywords.iter().filter(|k| !k.trim().is_empty()).cloned().collect(),
        "person" => p.people().into_iter().map(str::to_string).collect(),
        // Every photo has a face count, 0 when none (#1112).
        "faces" => vec![p.face_count().to_string()],
        "label" => p.label.map(|l| cat.label_name(l)).into_iter().collect(),
        "flag" => vec![flag_name(p.flag).to_string()],
        "rating" => vec![p.rating.to_string()],
        "kind" => vec![kind_name(p.kind).to_string()],
        "year" => {
            p.captured.as_deref().and_then(|c| c.get(..4)).filter(|y| y.chars().all(|c| c.is_ascii_digit())).map(str::to_string).into_iter().collect()
        }
        "iso" => p.meta.iso.map(|i| i.to_string()).into_iter().collect(),
        "focal" => p.meta.focal_mm.filter(|f| f.is_finite() && *f > 0.0).map(|f| format!("{}", (f * 10.0).round() / 10.0)).into_iter().collect(),
        "aperture" => p.meta.aperture.and_then(aperture_label).into_iter().collect(),
        "shutter" => crate::parse_shutter_seconds(&p.meta.shutter).and_then(shutter_label).into_iter().collect(),
        "format" => text(&p.format.to_uppercase()),
        "title" => text(&p.meta.title),
        "headline" => text(&p.meta.headline),
        "caption" => text(&p.meta.caption),
        "creator" => text(&p.meta.creator),
        "copyright" => text(&p.meta.copyright),
        "location" => text(&p.meta.location),
        "city" => text(&p.meta.city),
        "country" => text(&p.meta.country),
        "aspect" => aspect(p).into_iter().collect(),
        "preset" => presets(p),
        "ai" => ai_tools(p),
        _ => Vec::new(),
    }
}

pub fn aperture_label(f: f32) -> Option<String> {
    let f = f64::from(f);
    (f.is_finite() && f > 0.0).then(|| format!("f/{}", (f * 10.0).round() / 10.0))
}

pub fn shutter_label(secs: f64) -> Option<String> {
    if !(secs.is_finite() && secs > 0.0) {
        return None;
    }
    // Single shutter formatter (#1692).
    lcc_meta::format_exposure_time(secs).map(|text| format!("{text} s"))
}

pub fn is_numeric(field: &str) -> bool {
    matches!(field, "rating" | "year" | "iso" | "focal" | "aperture" | "shutter" | "faces")
}

pub fn sort_key(field: &str, value: &str) -> Option<f64> {
    match field {
        "aperture" => value.strip_prefix("f/").and_then(|v| v.parse().ok()),
        "shutter" => crate::parse_shutter_seconds(value),
        _ => value.parse().ok(),
    }
    .filter(|v: &f64| v.is_finite())
}

const RATIOS: [(u32, u32); 10] = [(1, 1), (5, 4), (4, 3), (7, 5), (3, 2), (16, 10), (5, 3), (16, 9), (2, 1), (3, 1)];

/// Developed aspect ratio (named if within 1% of `RATIOS`, else `W.WW:1` / `1:H.HH`).
pub fn aspect(p: &Photo) -> Option<String> {
    let d = &p.develop;
    let (mut w, mut h) = (f64::from(p.width), f64::from(p.height));
    if d.orientation.swaps_axes() {
        std::mem::swap(&mut w, &mut h);
    }
    let r = d.crop.geometry.rect;
    let (cw, ch) = match d.crop.aspect {
        Some((a, b)) if a > 0 && b > 0 => (f64::from(a), f64::from(b)),
        _ => (w * (r.x1 - r.x0).abs(), h * (r.y1 - r.y0).abs()),
    };
    if !(cw.is_finite() && ch.is_finite() && cw > 0.0 && ch > 0.0) {
        return None;
    }
    let (long, short, portrait) = if cw >= ch { (cw, ch, false) } else { (ch, cw, true) };
    let ratio = long / short;
    let named = RATIOS.iter().find(|(a, b)| (ratio / (f64::from(*a) / f64::from(*b)) - 1.0).abs() < 0.01);
    Some(match (named, portrait) {
        (Some((a, b)), false) => format!("{a}:{b}"),
        (Some((a, b)), true) => format!("{b}:{a}"),
        (None, false) => format!("{:.2}:1", ratio),
        (None, true) => format!("1:{:.2}", ratio),
    })
}

fn presets(p: &Photo) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for step in &p.history {
        if let Some(name) = step.label.strip_prefix(crate::model::PRESET_STEP_PREFIX).map(str::trim).filter(|n| !n.is_empty())
            && !out.iter().any(|o| o.eq_ignore_ascii_case(name))
        {
            out.push(name.to_string());
        }
    }
    out
}

fn ai_tools(p: &Photo) -> Vec<String> {
    use lcc_develop::MaskShape as S;
    let d = &p.develop;
    let mut out: Vec<&str> = Vec::new();
    if d.enhance.denoise_enabled() {
        out.push("Denoise");
    }
    if d.enhance.raw_details {
        out.push("Raw Details");
    }
    if d.enhance.super_resolution {
        out.push("Super Resolution");
    }
    if d.lens_blur.enabled {
        out.push("Lens Blur");
    }
    if d.skin.active() {
        out.push("Smooth Skin");
    }
    for c in d.masks.iter().flat_map(|m| m.components.iter()) {
        let name = match c.shape {
            S::Subject => "Subject mask",
            S::Sky => "Sky mask",
            S::Background => "Background mask",
            S::Object { .. } => "Object mask",
            S::Prompt { .. } | S::Concept { .. } => "Prompt mask",
            S::People { .. } => "People mask",
            S::Landscape { .. } => "Landscape mask",
            S::DepthRange { .. } => "Depth mask",
            _ => continue,
        };
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out.into_iter().map(str::to_string).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PhotoId, Source};

    fn photo() -> Photo {
        Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "jpg", 6000, 4000, "2026-09-20T10:00:00")
    }

    #[test]
    fn exposure_columns_pick_photos_by_aperture_shutter_and_iso() {
        let cat = Catalog::new();
        let mut p = photo();
        p.meta.aperture = Some(2.8);
        p.meta.shutter = "1/250".into();
        p.meta.iso = Some(400);
        let pick = |field: &str, v: &str| FacetPick { field: field.into(), values: vec![v.into()], none: false };
        for field in ["aperture", "shutter", "iso"] {
            let have = values(&p, &cat, field);
            assert_eq!(have.len(), 1, "{field} has one value");
            assert!(pick(field, &have[0]).matches(&p, &cat), "{field}: its own value picks it");
            assert!(sort_key(field, &have[0]).is_some(), "{field}: its value sorts as a number");
        }
        assert!(pick("aperture", "F/2.8").matches(&p, &cat), "any case");
        assert!(!pick("aperture", "f/4").matches(&p, &cat));
        assert!(!pick("shutter", "1/125 s").matches(&p, &cat));
        // a camera's spelling of a long exposure lands on the same value as a typed one
        let mut q = photo();
        q.meta.shutter = "2″".into();
        let mut r = photo();
        r.meta.shutter = "2".into();
        assert_eq!(values(&q, &cat, "shutter"), values(&r, &cat, "shutter"));
        // no value, or a hostile one, lists nothing and is picked by "none"
        let mut bad = photo();
        bad.meta.aperture = Some(f32::NAN);
        bad.meta.shutter = "-1/0".into();
        let none = |field: &str| FacetPick { field: field.into(), values: vec![], none: true };
        assert!(none("aperture").matches(&bad, &cat) && none("shutter").matches(&bad, &cat));
    }

    #[test]
    fn exposure_values_sort_by_their_number() {
        let mut ap = vec!["f/16", "f/2.8", "f/8"];
        ap.sort_by(|a, b| sort_key("aperture", a).unwrap_or(f64::MAX).total_cmp(&sort_key("aperture", b).unwrap_or(f64::MAX)));
        assert_eq!(ap, ["f/2.8", "f/8", "f/16"]);
        let mut sh: Vec<String> = [2.0, 1.0 / 250.0, 1.0 / 30.0, 0.5].into_iter().filter_map(shutter_label).collect();
        sh.sort_by(|a, b| sort_key("shutter", a).unwrap_or(f64::MAX).total_cmp(&sort_key("shutter", b).unwrap_or(f64::MAX)));
        let secs: Vec<f64> = sh.iter().filter_map(|v| sort_key("shutter", v)).collect();
        assert!(secs.windows(2).all(|w| w[0] < w[1]), "{sh:?} runs fastest to slowest");
        assert!(shutter_label(f64::INFINITY).is_none() && shutter_label(0.0).is_none() && aperture_label(-1.0).is_none());
        // third-stop times keep their value instead of rounding to a whole denominator (upstream #1692)
        for (t, want) in [(0.4, "0.4 s"), (1.0 / 2.8, "0.3571 s"), (1.0 / 3.0, "1/3 s"), (0.3, "0.3 s")] {
            assert_eq!(shutter_label(t).as_deref(), Some(want), "{t}");
        }
    }

    #[test]
    fn a_pick_with_none_lets_photos_without_a_value_through() {
        let cat = Catalog::new();
        let mut p = photo();
        let none = FacetPick { field: "title".into(), values: vec![], none: true };
        assert!(none.matches(&p, &cat));
        p.meta.title = "Sunset".into();
        assert!(!none.matches(&p, &cat));
        let sunset = FacetPick { field: "title".into(), values: vec!["sunset".into()], none: false };
        assert!(sunset.matches(&p, &cat));
    }

    #[test]
    fn aspect_names_common_ratios_and_turns_them_for_portraits() {
        let mut p = photo();
        (p.width, p.height) = (6000, 4000);
        assert_eq!(aspect(&p).as_deref(), Some("3:2"));
        (p.width, p.height) = (4000, 5000);
        assert_eq!(aspect(&p).as_deref(), Some("4:5"));
        (p.width, p.height) = (0, 5000);
        assert_eq!(aspect(&p), None);
    }
}
