//! The values a photo takes for each Metadata filter column (issue #218, #777), and the column picks the filter
//! holds for the fields it has no field of its own for: file format, the IPTC text fields, aspect ratio, develop
//! preset, AI tools, and "no value" for every field ([`FacetPick`]).

use serde::{Deserialize, Serialize};

use crate::{Catalog, Flag, MediaKind, Photo};

/// Every field a Metadata column can show: camera, lens, keyword, person, label, flag, rating, kind and the date
/// depths have filter fields of their own (only their "no value" pick goes through [`crate::Filter::facets`]), the
/// rest are picked through it.
///
/// `"year"`, `"month"` and `"day"` are the Date column's three depths (issue #1708): the same capture time
/// listed as `2026`, `2026-05` and `2026-05-14`, so a multi-day event can be narrowed to its day. The one Date
/// column (the `"year"` field) shows them as a tree; its rows pick through whichever depth they are at.
pub const FIELDS: [&str; 28] = [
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
    "month",
    "day",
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

/// Whether `field` is a Metadata column field.
pub fn is_field(field: &str) -> bool {
    FIELDS.contains(&field)
}

/// Every Metadata column field, in menu order.
pub fn all_fields() -> impl Iterator<Item = &'static str> {
    FIELDS.into_iter()
}

/// A Metadata column's pick on one field: photos having any of `values` (spelled as [`values`] gives them, any
/// case), or with `none`, also photos without a value for it. Empty values and no `none`: no constraint.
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

    /// Whether photo `p` passes this pick.
    pub fn matches(&self, p: &Photo, cat: &Catalog) -> bool {
        if self.is_empty() {
            return true;
        }
        let have = values(p, cat, &self.field);
        (self.none && have.is_empty()) || have.iter().any(|h| self.values.iter().any(|v| v.eq_ignore_ascii_case(h)))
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

/// The values `field` takes for photo `p` (several for keywords, people, presets and AI tools; none when it has
/// no value).
pub fn values(p: &Photo, cat: &Catalog, field: &str) -> Vec<String> {
    let text = |t: &str| if t.trim().is_empty() { Vec::new() } else { vec![t.trim().to_string()] };
    match field {
        "camera" => text(&p.meta.camera),
        "lens" => text(&p.meta.lens),
        "keyword" => p.meta.keywords.iter().filter(|k| !k.trim().is_empty()).cloned().collect(),
        "person" => p.people().into_iter().map(str::to_string).collect(),
        // every photo has a count, 0 when no face was found or drawn (issue #1112)
        "faces" => vec![p.face_count().to_string()],
        "label" => p.label.map(|l| cat.label_name(l)).into_iter().collect(),
        "flag" => vec![flag_name(p.flag).to_string()],
        "rating" => vec![p.rating.to_string()],
        "kind" => vec![kind_name(p.kind).to_string()],
        // the same capture day at the field's own depth (issue #1708): 2026, 2026-05, 2026-05-14. A time stated
        // only to the year or the month stands for the start of its period, as everywhere else in the library
        "year" | "month" | "day" => {
            let depth = match field {
                "year" => 4,
                "month" => 7,
                _ => 10,
            };
            // a capture time the library can't read as a date (an imported catalog copies what it holds verbatim)
            // lists nothing: what a column shows is what a click sends back
            p.captured.as_deref().and_then(|c| {
                let start = crate::dates::capture_start(c);
                let value = start.get(..depth)?.to_string();
                date_key(field, &value).then_some(value)
            })
            .into_iter()
            .collect()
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

/// Whether `value` is a date as the Date column's `field` (`"year"`: four digits; `"month"`: `YYYY-MM`;
/// `"day"`: `YYYY-MM-DD`) lists one: the shape a click can send back, with a real month and day.
pub fn date_key(field: &str, value: &str) -> bool {
    let digits = |a: usize, b: usize| value.get(a..b).is_some_and(|d| d.bytes().all(|c| c.is_ascii_digit()));
    let year = value.get(..4).is_some_and(|y| y != "0000") && digits(0, 4);
    let dashed = |i: usize| value.as_bytes().get(i) == Some(&b'-');
    let month = value.get(5..7).and_then(|m| m.parse::<u32>().ok()).is_some_and(|m| (1..=12).contains(&m));
    match field {
        "year" => value.len() == 4 && year,
        "month" => value.len() == 7 && year && dashed(4) && digits(5, 7) && month,
        // a real day: `normalize_iso` refuses the days that would roll over into the next month
        "day" => value.len() == 10 && year && dashed(4) && digits(5, 7) && dashed(7) && digits(8, 10) && crate::dates::normalize_iso(value).is_some(),
        _ => false,
    }
}

/// An f-number as a Metadata column lists it: `f/2.8`, `f/8`, `f/1.4` (one decimal, a whole number without
/// it). `None` for anything that isn't a positive, finite f-number.
pub fn aperture_label(f: f32) -> Option<String> {
    let f = f64::from(f);
    (f.is_finite() && f > 0.0).then(|| format!("f/{}", (f * 10.0).round() / 10.0))
}

/// An exposure time (seconds) as a Metadata column lists it: `1/250 s` and `1/3 s` for a near-exact reciprocal,
/// else seconds to four significant digits (`0.4 s`, `0.3571 s`, `2 s`, `30 s`). `None` for anything that isn't a
/// positive, finite time.
pub fn shutter_label(secs: f64) -> Option<String> {
    if !(secs.is_finite() && secs > 0.0) {
        return None;
    }
    // the one shutter formatter: `1/3 s`, `0.4 s`, `0.3571 s`, never a third-stop time rounded to a whole
    // denominator (upstream #1692)
    lcc_meta::format_exposure_time(secs).map(|text| format!("{text} s"))
}

/// The number a numeric Metadata column's value sorts by: the value itself, an aperture's f-number, a
/// shutter speed's seconds. `None` when it isn't one.
pub fn sort_key(field: &str, value: &str) -> Option<f64> {
    match field {
        "aperture" => value.strip_prefix("f/").and_then(|v| v.parse().ok()),
        "shutter" => crate::parse_shutter_seconds(value),
        // `2026`, `2026-05`, `2026-05-14`: one number each, so the months and days of a year order by date
        "year" | "month" | "day" => value.replace('-', "").parse().ok(),
        _ => value.parse().ok(),
    }
    .filter(|v: &f64| v.is_finite())
}

/// The named ratios an aspect is shown as, width first (a portrait photo turns them round).
const RATIOS: [(u32, u32); 10] = [(1, 1), (5, 4), (4, 3), (7, 5), (3, 2), (16, 10), (5, 3), (16, 9), (2, 1), (3, 1)];

/// The photo's aspect ratio as developed (its crop and orientation): a common ratio (`3:2`, `4:5`, `16:9`…) when
/// within 1 % of one, else width:height to two decimals (`1.85:1`). `None` without a size.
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

/// The develop presets applied to the photo, as its history names them (`Preset: <name>`), each once.
fn presets(p: &Photo) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for step in &p.history {
        if let Some(name) = step.label.strip_prefix("Preset: ").map(str::trim).filter(|n| !n.is_empty())
            && !out.iter().any(|o| o.eq_ignore_ascii_case(name))
        {
            out.push(name.to_string());
        }
    }
    out
}

/// The AI and machine-learning tools the photo's current settings use.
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

    /// Issue #1708: the Date column lists a capture time at three depths, so a multi-day event narrows to its day.
    #[test]
    fn the_date_column_lists_the_year_the_month_and_the_day() {
        let cat = Catalog::new();
        let mut p = photo();
        p.captured = Some("2026-09-20T10:00:00".into());
        assert_eq!(values(&p, &cat, "year"), ["2026"]);
        assert_eq!(values(&p, &cat, "month"), ["2026-09"]);
        assert_eq!(values(&p, &cat, "day"), ["2026-09-20"]);
        // a time stated only to the year or the month stands for the first day of its period
        let mut partial = photo();
        partial.captured = Some("1983-04".into());
        assert_eq!(values(&partial, &cat, "year"), ["1983"]);
        assert_eq!(values(&partial, &cat, "month"), ["1983-04"]);
        assert_eq!(values(&partial, &cat, "day"), ["1983-04-01"]);
        partial.captured = Some("1983".into());
        assert_eq!(values(&partial, &cat, "month"), ["1983-01"]);
        assert_eq!(values(&partial, &cat, "day"), ["1983-01-01"]);
        // a capture time the library can't read as a date lists nothing, so no click sends back a value it can't take
        let mut corrupt = photo();
        corrupt.captured = Some("20x6-05-14T08:00:00".into());
        for field in ["year", "month", "day"] {
            assert!(values(&corrupt, &cat, field).is_empty(), "{field}: {corrupt:?}");
        }
        corrupt.captured = Some("2026-5-14".into());
        assert_eq!(values(&corrupt, &cat, "year"), ["2026"], "the year it does start with");
        assert!(values(&corrupt, &cat, "month").is_empty() && values(&corrupt, &cat, "day").is_empty(), "2026-5-14 is no month or day");
        // no capture time: no value, and the Unknown row picks it
        p.captured = None;
        for field in ["year", "month", "day"] {
            assert!(values(&p, &cat, field).is_empty(), "{field}");
            assert!(FacetPick { field: field.into(), values: vec![], none: true }.matches(&p, &cat), "{field}: none");
        }
        // a pick at a depth filters exactly the photos in that period
        let mut may = photo();
        may.captured = Some("2026-05-14T08:00:00".into());
        let mut june = photo();
        june.captured = Some("2026-06-02T08:00:00".into());
        let pick = |field: &str, v: &str| FacetPick { field: field.into(), values: vec![v.into()], none: false };
        assert!(pick("year", "2026").matches(&may, &cat) && pick("year", "2026").matches(&june, &cat));
        assert!(pick("month", "2026-05").matches(&may, &cat) && !pick("month", "2026-05").matches(&june, &cat));
        assert!(pick("day", "2026-05-14").matches(&may, &cat) && !pick("day", "2026-05-14").matches(&june, &cat));
        assert!(!pick("day", "2026-05-13").matches(&may, &cat));
        assert!(pick("day", "2026-05-14").matches(&may, &cat), "the value a column lists is the value a click sends");
        // the three depths sort by date: a year, a month and a day of it
        assert!(sort_key("year", "2026").zip(sort_key("year", "2031")).is_some_and(|(a, b)| a < b));
        assert!(sort_key("month", "2026-05").zip(sort_key("month", "2026-09")).is_some_and(|(a, b)| a < b));
        assert!(sort_key("day", "2026-05-14").zip(sort_key("day", "2026-05-20")).is_some_and(|(a, b)| a < b));
    }

    #[test]
    fn date_keys_are_validated_per_depth() {
        for (field, good) in [
            ("year", &["2026", "1983"][..]),
            ("month", &["2026-05", "1983-12"][..]),
            ("day", &["2026-05-14", "1984-02-29"][..]),
        ] {
            for v in good {
                assert!(date_key(field, v), "{field} {v}");
            }
        }
        for (field, bad) in [
            ("year", &["20x6", "é202", "2026-05", "202", "0000", ""][..]),
            ("month", &["2026", "2026-5", "2026-13", "2026-00", "2026/05", "2026-05-14", " 2026-05"][..]),
            ("day", &["2026-05", "2026-05-1", "2026-02-30", "2026-13-01", "2026-05-14T10:00", "2026-5-14"][..]),
        ] {
            for v in bad {
                assert!(!date_key(field, v), "{field} {v:?}");
            }
        }
        // the fields that aren't dates have no date keys
        assert!(!date_key("camera", "2026") && !date_key("iso", "2026"));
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
