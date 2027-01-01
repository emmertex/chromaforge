//! Capture One develop settings for the catalog import ([`crate::capture_one_catalog`]).
//!
//! Capture One keeps a variant's develop settings in `ZVARIANTLAYER`, one row per layer, told apart by the
//! Core Data entity in `Z_ENT` (named in `ZENTITIES`): the *adjustment* layer holds what the user set (a column
//! the user never touched is NULL), *style* layers what applied styles set, and the *default* layer the camera's
//! defaults (every column filled). Exposure, Brightness and the Levels are the variant's *effective* value: the
//! adjustment layer's, else a style's, else the default layer's (Capture One can save them as the camera's defaults),
//! imported when it differs from neutral by more than a tolerance (float noise left by a reset isn't an edit). The
//! other settings count as the variant's when the adjustment layer (else a style) sets them to something other than
//! the default.
//!
//! Imported so far: exposure, brightness, levels (per channel, input and output), the curves (RGB, red, green,
//! blue), negative Highlight, Shadow (a positive one at twice its value, held to the app's range), Saturation
//! (see [`vibrance_for_saturation`]), the orientation and straighten angle, the crop and its aspect, flips and white
//! balance. Every other setting a variant uses, and any of those whose stored value can't be read, is named in the
//! import report as not imported (Contrast, White, Black, Clarity and Structure, positive Highlight, and
//! positive Saturation on a rendered file: their scales differ from the app's by more than a factor can bridge). Local
//! adjustment layers are not imported. A raw's film curve (`ZFILMCURVE`, the
//! effective value) is kept as the stem of its file name: the import turns it into the base curve of that name when
//! the file is installed (see `crate::lightroom_catalog`). The ICC profile choice is left out on purpose: photos get
//! the app's standard camera colour, except that a raw given a base curve gets the app's own (Built-in) colour.
//!
//! How Capture One writes the values (observed in catalogs written by Capture One 16.x, own design; no Capture One
//! code or documentation was used):
//! - `ZCROP` `cx;cy;w;h`: the crop's centre in the stored image's pixels (before any rotation), its width and height
//!   in pixels of the rotated (shown) frame.
//! - `ZROTATION` degrees, the whole turn: the camera's orientation (the default layer's value) plus quarter turns
//!   and the straighten angle.
//! - `ZFLIP` 0 none, 1 horizontal, 2 vertical.
//! - `ZWHITEBALANCE` `r;g;b`: the gains on the camera's raw channels (green 1).
//! - `ZEXPOSURE` EV.
//! - `ZBRIGHTNESS` −50..50 (fractions are common; the app's slider runs −100..100 with the same effect: doubled).
//! - `ZHIGHLIGHTRECOVERY`, `ZSHADOWRECOVERY`, `ZSATURATION` −100..100, stored as the slider shows them (Highlight and
//!   Shadow are the High Dynamic Range tool's, with `ZWHITERECOVERY` and `ZBLACKRECOVERY`).
//! - `ZGRADATIONCURVE[RED|GREEN|BLUE]` `x,y;x,y;…`: curve points, 0..1 (0..255 accepted); `…Y` (the luma curve) has
//!   no equivalent.
//! - Levels, one text per column with four slots `red;green;blue;master`: `ZLEVELSSHADOW` and `ZLEVELSHIGHLIGHT`
//!   (the input black and white points) and `ZLEVELSTARGETSHADOW` and `ZLEVELSTARGETHIGHLIGHT` (the output levels),
//!   all 0..1 of the 0..255 scale, and `ZMIDTONE`, the signed midtone (−1..1, 0 neutral, as the tool shows it). The
//!   values are stored to three decimals, and Capture One itself renders a reopened catalog from them, so they are
//!   read exactly, not snapped to whole levels. A black point above the white point is stored as it is (the channel
//!   is inverted); nothing is swapped. Output levels count only while `ZLEVELSTARGETENABLE` isn't 0.
//!
//! Values that don't read as described are reported, never guessed: the setting is named in
//! [`CaptureOneDevelop::not_imported`]. So is a second adjustment layer row on one variant (only one is read).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::AtomicBool;

use lcc_develop::DevelopSettings;
use lcc_geom::{Affine, Orientation, Point};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::lightroom_catalog::{Reader, Row};

/// Which way Capture One's `ZROTATION` turns: +1 when a positive angle turns the picture clockwise as shown.
/// Checked against Capture One's exports of a straightened landscape and a portrait photo.
pub(crate) const ROTATION_SIGN: f64 = 1.0;

/// The settings of one variant this import brings across, as Capture One stores them, with the names of the
/// settings it uses that aren't imported. Kept in the import archive.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureOneDevelop {
    /// Exposure (EV), when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure: Option<f64>,
    /// The whole turn in degrees (`ZROTATION` of the adjustment layer, else of the default layer).
    pub rotation: f64,
    /// The camera's orientation in degrees (the default layer's `ZROTATION`): what the file's own orientation shows.
    pub camera_rotation: f64,
    /// `ZFLIP`, when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flip: Option<i64>,
    /// `ZCROP` (`cx, cy, w, h`), when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crop: Option<[f64; 4]>,
    /// `ZCROPASPECTRATIONAME`, when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aspect: Option<String>,
    /// The stored image's size in pixels, as Capture One has it (`ZWIDTH`, `ZHEIGHT`): the frame of the crop.
    pub size: [f64; 2],
    /// White balance through the camera's matrices, when the variant's differs from as shot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub white: Option<White>,
    /// Sliders brought across by a factor, by the app's name (`light.brightness`, `light.highlights`, …), on the
    /// app's scale.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub sliders: BTreeMap<String, f64>,
    /// Saturation as Capture One stores it (−100..100), when set: the app's Saturation or Vibrance, or nothing,
    /// depending on the sign and the file ([`partial_for`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saturation: Option<f64>,
    /// Point curves (0..1, `[in, out]`) by the app's channel name (`master`, `red`, `green`, `blue`).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub curves: BTreeMap<String, Vec<[f64; 2]>>,
    /// Levels by the app's channel name: black, midtone (−1..1), white, output black, output white (0..255).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub levels: BTreeMap<String, [f64; 5]>,
    /// Whether an imported channel has its black and white points closer together than the Levels tool allows
    /// (it moves them apart on import).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub levels_too_close: bool,
    /// Whether a Levels column holds something other than four numbers: the variant's Levels are skipped.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub levels_unreadable: bool,
    /// The raw's film curve (`ZFILMCURVE`, the effective value) as the stem of its curve file: `<Camera>-Auto.fcrv` is
    /// `<Camera>-Auto`, the base curve `base:<Camera>-Auto` once such a file is installed. Not set for a rendered file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub film_curve: Option<String>,
    /// Whether the film curve column holds something that isn't a file name: no curve is set.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub film_curve_unreadable: bool,
    /// Whether the curve is the variant's own choice (an adjustment or style sets a curve other than the camera's
    /// default): an edit. The camera's default curve is what an unedited raw has.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub film_curve_own: bool,
    /// The camera's default curve (the default layer's, as a file stem) when the variant chose another one: what the
    /// photo's baseline has, with the own choice on top as an edit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub film_curve_default: Option<String>,
    /// The settings the variant uses that this import doesn't bring across (names as Capture One shows them).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub not_imported: Vec<String>,
    /// Whether a setting this import writes holds a value it couldn't read or place. Such a setting is not one at its
    /// default, so Update Existing takes nothing back on this variant.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unreadable: bool,
}

/// A white balance as Kelvin and tint, with the as-shot white it is measured against, both through the
/// camera's matrices (`lcc_camdb`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct White {
    pub temp: f64,
    pub tint: f64,
    pub as_shot_temp: f64,
    pub as_shot_tint: f64,
}

/// The settings named in the report, by the Capture One tool they belong to: columns that start with a prefix
/// count for that tool. Columns not listed (bookkeeping, the ICC profile, values Capture One computes itself,
/// brush settings) are never reported.
const TOOLS: &[(&str, &[&str])] = &[
    ("Brightness", &["ZBRIGHTNESS"]),
    ("Contrast", &["ZCONTRAST"]),
    ("Saturation", &["ZSATURATION"]),
    ("Highlight", &["ZHIGHLIGHTRECOVERY"]),
    ("Shadow", &["ZSHADOWRECOVERY"]),
    ("White", &["ZWHITERECOVERY"]),
    ("Black", &["ZBLACKRECOVERY"]),
    ("Levels", &["ZLEVELSHIGHLIGHT", "ZLEVELSSHADOW", "ZMIDTONE", "ZLEVELSTARGETHIGHLIGHT", "ZLEVELSTARGETSHADOW"]),
    ("Curve", &["ZGRADATIONCURVE"]),
    ("Base Characteristics curve", &["ZFILMCURVE"]),
    ("Clarity", &["ZCLARITY"]),
    ("Structure", &["ZCLARITYSTRUCTURE"]),
    ("Clarity method", &["ZCLARITYMETHOD"]),
    ("Luma curve", &["ZGRADATIONCURVEY"]),
    ("Dehaze", &["ZDEHAZEAMOUNT", "ZDEHAZECOLOR"]),
    ("Sharpening", &["ZUSM"]),
    (
        "Noise Reduction",
        &[
            "ZNOISEREDUCTIONAMOUNT",
            "ZNOISEDETAILSAMOUNT",
            "ZCNRAMOUNT",
            "ZSURFACESMOOTHNESSAMOUNT",
            "ZCLEANLONGEXPOSUREAMOUNT",
            "ZDENOISEMETHOD",
            "ZAIDENOISEAMOUNT",
        ],
    ),
    ("Moiré", &["ZMOIRE"]),
    ("Film Grain", &["ZFILMGRAIN", "ZFINEGRAINAMOUNT"]),
    ("Black & White", &["ZBW"]),
    ("Color Balance", &["ZCOLORBALANCE"]),
    ("Color Editor", &["ZCOLORCORRECTIONS"]),
    ("Keystone", &["ZGEOMETRYKEYSTONE", "ZGEOMETRYCANVASCLIPPING", "ZCORRESPONDINGPOINTS"]),
    ("LCC", &["ZLENSLCC", "ZLENSCOLORCASTENABLED", "ZLENSDUSTREMOVALENABLED"]),
    (
        "Lens Correction",
        &[
            "ZLENSDISTORTION",
            "ZLENSLIGHTFALLOFF",
            "ZLENSRADIALBLUR",
            "ZLENSCHROMABRENABLED",
            "ZLENSCHROMABRORIGIN",
            "ZLENSCUSTOMCHROMABR",
            "ZLENSPURPLEFRINGINGAMOUNT",
            "ZLENSCHROMAFRINGING",
            "ZLENSDIFFRACTIONCORRECTIONENABLED",
            "ZLENSIDGUID",
            "ZLENSFOCALLENGTH",
            "ZLENSAPERTURE",
            "ZLENSOPTICCENTERENABLED",
            "ZLENSSHIFT",
            "ZLENSTILT",
            "ZLENSVIGNETTING",
        ],
    ),
    ("Spot Removal", &["ZSPOTS", "ZRELATIVESPOTS", "ZRELATIVEDUST"]),
    ("Crop outside the image", &["ZCROPOUTSIDEIMAGE"]),
    ("Portrait retouching", &["ZRETOUCHING"]),
];

/// Columns this import reads for itself.
const IMPORTED: &[&str] = &["ZEXPOSURE", "ZROTATION", "ZFLIP", "ZCROP", "ZCROPASPECTRATIONAME", "ZWHITEBALANCE", "ZLEVELSTARGETENABLE"];

/// A slider read from one column, with a factor onto the app's scale for each sign.
struct Slider {
    column: &'static str,
    group: &'static str,
    name: &'static str,
    negative: f64,
    /// `None`: positive values aren't imported (the report names them as `positive_name`).
    positive: Option<f64>,
    positive_name: &'static str,
}

/// Sliders imported with a factor, each measured against Capture One's own exports: Brightness has the same effect on
/// twice the range (to 0.2 of an 8-bit level); a negative Highlight is close to the app's own (strong values stay
/// lighter in very bright areas); a negative Shadow needs a little more than the app's (1.2 times), a positive Shadow
/// twice as much (held to the app's 100: Capture One's +100 reaches about twice as far as the app's slider can, and
/// strong lifts stay darker than in Capture One), and Capture One's positive Highlight reaches further than the app's
/// slider can, so it isn't imported. Saturation depends on the file ([`partial_for`]). Contrast, White, Black, Clarity
/// and Structure stay in the report; no guessed factor is applied.
const SLIDERS: &[Slider] = &[
    Slider { column: "ZBRIGHTNESS", group: "light", name: "brightness", negative: 2.0, positive: Some(2.0), positive_name: "" },
    Slider {
        column: "ZHIGHLIGHTRECOVERY",
        group: "light",
        name: "highlights",
        negative: 1.0,
        positive: None,
        positive_name: "Highlight (positive values)",
    },
    Slider { column: "ZSHADOWRECOVERY", group: "light", name: "shadows", negative: 1.2, positive: Some(2.0), positive_name: "" },
];

/// What Capture One's Saturation is worth in the app. Negative values go one to one: they desaturate evenly in both
/// (the app doesn't darken the most saturated colours as Capture One does). Capture One's positive Saturation leaves
/// strongly saturated colours alone and lifts the rest, like the app's Vibrance and unlike its Saturation, so on a raw
/// it becomes Vibrance by this table (Capture One's value, the app's Vibrance), linear between the points and from 0
/// at 0: it comes from the fits of one scene with large near-neutral areas, one with strong colours and a colour chart.
const VIBRANCE_FOR_SATURATION: [(f64, f64); 3] = [(25.0, 45.0), (50.0, 80.0), (100.0, 100.0)];

/// The app's Vibrance for a positive Capture One Saturation on a raw ([`VIBRANCE_FOR_SATURATION`]).
pub fn vibrance_for_saturation(saturation: f64) -> f64 {
    let s = saturation.clamp(0.0, 100.0);
    let mut from = (0.0, 0.0);
    for point in VIBRANCE_FOR_SATURATION {
        if s <= point.0 {
            return from.1 + (point.1 - from.1) * (s - from.0) / (point.0 - from.0);
        }
        from = point;
    }
    from.1
}

/// An exposure this close to 0 EV (a thousandth, finer than the slider's 0.01 step) is none: Capture One's catalogs
/// hold float noise such as 1e-8 where an exposure was set back to 0.
const EXPOSURE_NEUTRAL: f64 = 1e-3;

/// A slider this close to 0 (in Capture One's units, where the sliders' step is 1) is none, for the same reason.
const SLIDER_NEUTRAL: f64 = 1e-3;

/// A Levels value within this of neutral (in Capture One's 0..1 units, finer than the three decimals it stores) is
/// neutral.
const LEVELS_NEUTRAL: f64 = 1e-4;

/// The columns of the default layer that are always kept: Exposure, Brightness and Levels apply from the camera's
/// defaults too.
const TONE_DEFAULTS: &[&str] = &[
    "ZFILMCURVE",
    "ZEXPOSURE",
    "ZBRIGHTNESS",
    "ZHIGHLIGHTRECOVERY",
    "ZSHADOWRECOVERY",
    "ZSATURATION",
    "ZLEVELSSHADOW",
    "ZLEVELSHIGHLIGHT",
    "ZMIDTONE",
    "ZLEVELSTARGETSHADOW",
    "ZLEVELSTARGETHIGHLIGHT",
    "ZLEVELSTARGETENABLE",
];

/// Curve columns and the app's channel they become.
const CURVES: &[(&str, &str)] =
    &[("ZGRADATIONCURVE", "master"), ("ZGRADATIONCURVERED", "red"), ("ZGRADATIONCURVEGREEN", "green"), ("ZGRADATIONCURVEBLUE", "blue")];

/// Levels columns, in the order [`levels_of`] reads them: black, midtone, white, output black, output white.
const LEVELS: [&str; 5] = ["ZLEVELSSHADOW", "ZMIDTONE", "ZLEVELSHIGHLIGHT", "ZLEVELSTARGETSHADOW", "ZLEVELSTARGETHIGHLIGHT"];

/// The value of each [`LEVELS`] column that changes nothing, in Capture One's units (0..1; the midtone signed).
const LEVELS_AT_REST: [f64; 5] = [0.0, 0.0, 1.0, 0.0, 1.0];

/// The app's channel of each slot of a Levels value, in the order Capture One stores them.
const LEVELS_SLOTS: [&str; 4] = ["red", "green", "blue", "master"];

/// A column's tool in the report, or `None` for a column that is never reported. A longer prefix wins
/// (`ZLENSLCC…` is LCC, other `ZLENS…` columns lens correction).
fn tool_of(column: &str) -> Option<&'static str> {
    TOOLS
        .iter()
        .flat_map(|(tool, prefixes)| prefixes.iter().filter(|p| column.starts_with(**p)).map(move |p| (p.len(), *tool)))
        .max_by_key(|(len, _)| *len)
        .map(|(_, tool)| tool)
}

fn wanted(column: &str) -> bool {
    IMPORTED.contains(&column) || tool_of(column).is_some()
}

/// The numbers in a Capture One value list (`1.0;2;3`, `0,0;1,1`, `a|b`), or nothing when any part isn't one. An
/// empty slot isn't one: skipping it would move the values after it into another channel or coordinate. One
/// separator after the last value is allowed.
fn numbers(s: &str) -> Option<Vec<f64>> {
    const SEPARATORS: [char; 3] = [';', ',', '|'];
    let s = s.trim();
    let s = s.strip_suffix(SEPARATORS).unwrap_or(s);
    let parts: Vec<&str> = s.split(SEPARATORS).take(4097).collect();
    if parts.len() > 4096 {
        return None;
    }
    parts.iter().map(|t| t.trim().parse::<f64>().ok().filter(|v| v.is_finite())).collect()
}

/// Whether two stored values say the same: numbers within a thousandth (Capture One writes the same gains as
/// `1.852` and `1.852000`), lists of numbers element by element, anything else as written.
fn same(a: &Value, b: &Value) -> bool {
    let close = |x: f64, y: f64| (x - y).abs() <= 1e-3 * x.abs().max(y.abs()).max(1.0);
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_f64(), y.as_f64()) {
            (Some(x), Some(y)) => close(x, y),
            _ => x == y,
        },
        (Value::String(x), Value::String(y)) => {
            x == y || matches!((numbers(x), numbers(y)), (Some(p), Some(q)) if p.len() == q.len() && p.iter().zip(&q).all(|(x, y)| close(*x, *y)))
        }
        _ => a == b,
    }
}

fn is_set(v: Option<&Value>) -> Option<&Value> {
    v.filter(|v| !v.is_null())
}

/// One variant's layers: the adjustment layer's and the styles' set columns (the adjustment layer first, then
/// the styles in their order), the default layer's values for those columns, and how many local adjustment
/// layers it has.
/// The most style layers read for one variant.
const MAX_STYLE_LAYERS: usize = 64;

#[derive(Debug, Default)]
pub(crate) struct Layers {
    adjustment: Row,
    styles: Vec<(i64, Row)>,
    /// Whether the variant has more style layers than are read ([`MAX_STYLE_LAYERS`]).
    styles_left_out: bool,
    default: Row,
    local: usize,
    /// How many of the local adjustment layers have Levels set to something other than neutral.
    local_levels: usize,
    /// How many adjustment layer rows the variant has (the last one read is used).
    adjustments: usize,
    /// A second adjustment layer row took another's place: one of the two isn't imported.
    extra_adjustment: bool,
}

impl Layers {
    /// The variant's own value of `column`: the adjustment layer's, else the first style's that sets it.
    fn own(&self, column: &str) -> Option<&Value> {
        is_set(self.adjustment.get(column)).or_else(|| self.styles.iter().find_map(|(_, s)| is_set(s.get(column))))
    }

    fn default(&self, column: &str) -> Option<&Value> {
        is_set(self.default.get(column))
    }

    /// The variant's value of `column` when it differs from the default.
    fn changed(&self, column: &str) -> Option<&Value> {
        self.own(column).filter(|v| self.default(column).is_none_or(|d| !same(v, d)))
    }

    /// What applies to the variant: the adjustment layer's value, else a style's, else the default layer's (Capture
    /// One can save settings as the camera's defaults, so this isn't necessarily neutral).
    fn effective(&self, column: &str) -> Option<&Value> {
        self.own(column).or_else(|| self.default(column))
    }
}

/// The layers of every variant in `ZVARIANTLAYER`, by variant key. The table is streamed twice so only what is
/// needed is kept: first the adjustment and style layers' set columns, then the default layer's values for those
/// columns. A catalog without the table, or without the entity names, has no develop settings to read.
pub(crate) fn read_layers(reader: &Reader, entities: &HashMap<i64, String>, cancel: &AtomicBool) -> Result<HashMap<i64, Layers>, String> {
    let kind = |name: &str| entities.iter().filter(|(_, n)| n.as_str() == name).map(|(e, _)| *e).collect::<HashSet<i64>>();
    let (adjustment, default, style, local) =
        (kind("VariantAdjustmentLayer"), kind("VariantDefaultLayer"), kind("VariantStyleLayer"), kind("LocalAdjustmentsLayer"));
    let mut out: HashMap<i64, Layers> = HashMap::new();
    if adjustment.is_empty() || default.is_empty() {
        return Ok(out);
    }
    let key = |r: &Row, k: &str| r.get(k).and_then(Value::as_i64);
    // (the rows are filtered as they are streamed, so the walk itself charges nothing: what is kept of them is
    // charged to the import's memory budget here)
    let keep = |row: &Row| reader.charge("develop layers", crate::lightroom_catalog::row_bytes(row));
    let variant_of = |out: &HashMap<i64, Layers>, variant: i64| -> Result<(), String> {
        if out.contains_key(&variant) { Ok(()) } else { reader.charge("develop layers", std::mem::size_of::<(i64, Layers)>()) }
    };
    reader.each_row("ZVARIANTLAYER", false, false, cancel, |row, _| {
        let (Some(ent), Some(variant)) = (key(&row, "Z_ENT"), key(&row, "ZVARIANT").filter(|v| *v > 0)) else { return Ok(()) };
        let set = |row: Row| -> Row { row.into_iter().filter(|(k, v)| !v.is_null() && wanted(k)).collect() };
        if adjustment.contains(&ent) {
            let row = set(row);
            keep(&row)?;
            variant_of(&out, variant)?;
            let layers = out.entry(variant).or_default();
            layers.extra_adjustment |= layers.adjustments > 0 && !(layers.adjustment.is_empty() && row.is_empty());
            layers.adjustments = layers.adjustments.saturating_add(1);
            layers.adjustment = row;
        } else if style.contains(&ent) {
            let index = key(&row, "ZINDEX").unwrap_or(0);
            variant_of(&out, variant)?;
            let styles = &mut out.entry(variant).or_default().styles;
            if styles.len() < MAX_STYLE_LAYERS {
                let row = set(row);
                keep(&row)?;
                styles.push((index, row));
            } else {
                out.entry(variant).or_default().styles_left_out = true;
            }
        } else if local.contains(&ent) && row.get("ZENABLED").and_then(number_of) != Some(0.0) {
            variant_of(&out, variant)?;
            let layers = out.entry(variant).or_default();
            layers.local = layers.local.saturating_add(1);
            if uses_levels(&row) {
                layers.local_levels = layers.local_levels.saturating_add(1);
            }
        }
        Ok(())
    })?;
    for layers in out.values_mut() {
        layers.styles.sort_by_key(|(index, _)| *index);
    }
    // the default layer: its rotation always (the camera's orientation), the tone columns that apply from the camera's
    // defaults (see [`TONE_DEFAULTS`]), the rest where the variant sets something
    reader.each_row("ZVARIANTLAYER", false, false, cancel, |row, _| {
        let (Some(ent), Some(variant)) = (key(&row, "Z_ENT"), key(&row, "ZVARIANT")) else { return Ok(()) };
        if !default.contains(&ent) {
            return Ok(());
        }
        // (a variant with no adjustment or style layer has nothing to import, unless its camera default sets
        // Exposure, Brightness or Levels: Capture One can save those as defaults)
        if !out.contains_key(&variant) && !(variant > 0 && default_applies(&row)) {
            return Ok(());
        }
        variant_of(&out, variant)?;
        let layers = out.entry(variant).or_default();
        let used: HashSet<String> = layers.adjustment.keys().chain(layers.styles.iter().flat_map(|(_, s)| s.keys())).cloned().collect();
        layers.default =
            row.into_iter().filter(|(k, v)| !v.is_null() && (k == "ZROTATION" || used.contains(k) || TONE_DEFAULTS.contains(&k.as_str()))).collect();
        keep(&layers.default)
    })?;
    Ok(out)
}

/// Whether an exposure is a setting: finite and more than [`EXPOSURE_NEUTRAL`] from 0.
fn exposure_is_set(e: f64) -> bool {
    e.is_finite() && e.abs() > EXPOSURE_NEUTRAL
}

/// Whether a slider value is a setting: finite and not under [`SLIDER_NEUTRAL`] from 0.
fn slider_is_set(v: f64) -> bool {
    v.is_finite() && v.abs() >= SLIDER_NEUTRAL
}

/// Whether a camera default layer sets an exposure, a slider or Levels that apply to every photo that keeps them.
fn default_applies(row: &Row) -> bool {
    row.get("ZFILMCURVE").is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()))
        // (an exposure that can't be read counts: the variant is read so that it is reported)
        || row.get("ZEXPOSURE").is_some_and(|v| !v.is_null() && number_of(v).is_none_or(exposure_is_set))
        // (one that can't be read counts here too)
        || SLIDERS.iter().map(|s| s.column).chain(["ZSATURATION"]).any(|c| row.get(c).is_some_and(|v| !v.is_null() && number_of(v).is_none_or(slider_is_set)))
        || uses_levels(row)
}

/// Whether a layer row has any Levels column set to something other than neutral (read as [`slots_of`] reads it).
fn uses_levels(row: &Row) -> bool {
    LEVELS.iter().zip(LEVELS_AT_REST).any(|(column, rest)| {
        row.get(*column).and_then(Value::as_str).and_then(numbers).is_some_and(|n| n.iter().any(|v| (v - rest).abs() > LEVELS_NEUTRAL))
    })
}

/// A crop rectangle that is a crop: finite, positive size.
fn crop_of(v: &Value) -> Option<[f64; 4]> {
    let n = numbers(v.as_str()?)?;
    let [cx, cy, w, h] = <[f64; 4]>::try_from(n).ok()?;
    (w > 0.0 && h > 0.0 && cx.is_finite() && cy.is_finite()).then_some([cx, cy, w, h])
}

fn gains(v: &Value) -> Option<[f32; 3]> {
    let n = numbers(v.as_str()?)?;
    let [r, g, b] = <[f64; 3]>::try_from(n).ok()?;
    let ok = |x: f64| x > 1e-4 && x < 1e4;
    (ok(r) && ok(g) && ok(b)).then_some([r as f32, g as f32, b as f32])
}

/// White balance gains on a camera's raw channels as Kelvin and tint, read the way the app reads a raw's own gains
/// (`crate::files::WbScaleOf`): through the camera's matrices when the app has them (`camera`: measured, or the
/// camera database's), else through the white a raw without colour tags has (`lcc_raw::color::as_shot_white_of`).
/// Only the change from as shot is applied ([`partial`]), so a raw whose own file carries matrices still gets
/// Capture One's change.
pub(crate) fn kelvin(camera: Option<&lcc_camdb::Entry>, gains: [f32; 3]) -> Option<(f64, f64)> {
    let none = lcc_raw::ColorData::default();
    let xy = match camera {
        Some(c) => c.as_shot_white_through(&none, Some(gains))?,
        None => lcc_raw::color::as_shot_white_of(&none, Some(gains)),
    };
    let (t, tint) = lcc_color::cct::xy_to_temp_tint(xy);
    (t.is_finite() && tint.is_finite() && t > 0.0).then_some((t, tint))
}

/// A stored number: a JSON number, or a string holding one.
pub(crate) fn number_of(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => v.as_f64(),
    }
    .filter(|x| x.is_finite())
}

/// A curve's points (`x,y;x,y;…`) in 0..1, sorted by input; `Some(empty)` for a straight line, `None` when the
/// value isn't a curve (odd count, too many points, outside the scale, two points at one input).
fn curve_of(v: &Value) -> Option<Vec<[f64; 2]>> {
    let n = numbers(v.as_str()?)?;
    if n.len() % 2 != 0 || n.len() < 4 || n.len() / 2 > lcc_develop::MAX_CURVE_POINTS {
        return None;
    }
    let max = n.iter().fold(0.0_f64, |m, x| m.max(*x));
    let scale = if max <= 1.0 {
        1.0
    } else if max <= 255.0 {
        255.0
    } else {
        return None;
    };
    let mut points: Vec<[f64; 2]> = n.as_chunks::<2>().0.iter().map(|[x, y]| [x / scale, y / scale]).collect();
    if points.iter().flatten().any(|x| !(0.0..=1.0).contains(x)) {
        return None;
    }
    points.sort_by(|a, b| a[0].total_cmp(&b[0]));
    if points.windows(2).any(|w| w[1][0] - w[0][0] < 1e-6) {
        return None;
    }
    Some(if points.iter().all(|p| (p[0] - p[1]).abs() < 1e-9) { Vec::new() } else { points })
}

/// A Levels column's four slots (`red;green;blue;master`), each within `lo..=hi`; `None` when the value isn't four such
/// numbers (a single number, another count, text, NaN, out of range).
fn slots_of(v: &Value, lo: f64, hi: f64) -> Option<[f64; 4]> {
    let n = <[f64; 4]>::try_from(numbers(v.as_str()?)?).ok()?;
    n.iter().all(|x| (lo..=hi).contains(x)).then_some(n)
}

/// The variant's Levels by the app's channel, from the effective value of each column ([`Layers::effective`]; a
/// column no layer sets is neutral): `red`, `green`, `blue` and `master`, each as black, midtone, white, output black
/// and output white on the app's scale (0..255, the midtone signed), for the channels that aren't neutral. Output
/// levels count only while `ZLEVELSTARGETENABLE` isn't 0. `None` when a Levels column holds something that isn't four
/// numbers in range (0..1, the midtone −1..1): reported, never guessed.
fn levels_of(layers: &Layers) -> Option<BTreeMap<String, [f64; 5]>> {
    let outputs = layers.effective("ZLEVELSTARGETENABLE").and_then(Value::as_f64) != Some(0.0);
    let mut columns = [[0.0; 4]; 5];
    for (i, column) in LEVELS.iter().enumerate() {
        columns[i] = match layers.effective(column) {
            Some(v) => slots_of(v, if i == 1 { -1.0 } else { 0.0 }, 1.0)?,
            None => [LEVELS_AT_REST[i]; 4],
        };
    }
    let mut out = BTreeMap::new();
    for (slot, name) in LEVELS_SLOTS.iter().enumerate() {
        let mut v: [f64; 5] = std::array::from_fn(|i| columns[i][slot]);
        if !outputs {
            (v[3], v[4]) = (LEVELS_AT_REST[3], LEVELS_AT_REST[4]);
        }
        if v.iter().zip(LEVELS_AT_REST).any(|(x, rest)| (x - rest).abs() > LEVELS_NEUTRAL) {
            // 0..1 of the 0..255 scale (the midtone is the tool's own signed value)
            out.insert((*name).to_string(), [v[0] * 255.0, v[1], v[2] * 255.0, v[3] * 255.0, v[4] * 255.0]);
        }
    }
    Some(out)
}

/// The stem of the curve file a `ZFILMCURVE` value names: `<Camera>-Auto.fcrv` is `<Camera>-Auto`. `Ok(None)` for an
/// empty value or the curve of a rendered file's format (`FileSystemTiff-Auto`: no tone of its own); `Err` for
/// anything that can't name a base curve (not text, control characters, path separators, too long).
fn film_curve_stem(v: &Value) -> Result<Option<String>, ()> {
    let Some(text) = v.as_str() else { return Err(()) };
    let name = text.trim();
    if name.is_empty() {
        return Ok(None);
    }
    let stem = match name.len().checked_sub(5).and_then(|at| name.get(at..)) {
        Some(ext) if ext.eq_ignore_ascii_case(".fcrv") => &name[..name.len() - 5],
        _ => name,
    };
    if !lcc_develop::base_curve::is_valid_id(&lcc_develop::base_curve::id_for(stem)) {
        return Err(());
    }
    Ok((!stem.starts_with("FileSystem")).then(|| stem.to_string()))
}

/// One variant's develop settings, for an image of `size` pixels shot on `camera` (Exif make and model).
pub(crate) fn develop_of(layers: &Layers, size: [f64; 2], camera: (&str, &str)) -> CaptureOneDevelop {
    let mut d = CaptureOneDevelop { size, ..Default::default() };
    let mut not_imported: BTreeMap<&'static str, ()> = BTreeMap::new();
    // Exposure, the sliders and the Levels are the effective values, not the change from the default layer: Capture One
    // can save them as the camera's defaults
    if let Some(v) = layers.effective("ZEXPOSURE") {
        match number_of(v) {
            Some(ev) => d.exposure = Some(ev).filter(|e| exposure_is_set(*e)),
            None => {
                not_imported.insert("Exposure (unreadable values)", ());
                d.unreadable = true;
            }
        }
    }
    // `None`: not set; `Some(None)`: set to something that isn't an angle
    let degrees = |v: &Value| number_of(v).filter(|x| x.abs() < 1e6);
    let camera_turn = layers.default("ZROTATION").map(degrees);
    let own_turn = layers.own("ZROTATION").map(degrees);
    d.camera_rotation = camera_turn.flatten().unwrap_or(0.0);
    // (a turn is the difference from the camera's: without the camera's own there is none to tell)
    d.rotation = own_turn.flatten().filter(|_| camera_turn != Some(None)).unwrap_or(d.camera_rotation);
    let turn_unreadable = camera_turn == Some(None) || own_turn == Some(None);
    if turn_unreadable {
        not_imported.insert("Rotation (unreadable values)", ());
        d.unreadable = true;
    }
    if let Some(v) = layers.changed("ZFLIP") {
        match number_of(v) {
            Some(0.0) => {}
            Some(1.0) => d.flip = Some(1),
            Some(2.0) => d.flip = Some(2),
            _ => {
                not_imported.insert("Flip (unreadable values)", ());
                d.unreadable = true;
            }
        }
    }
    // (an empty text is no crop)
    if let Some(v) = layers.own("ZCROP").filter(|v| v.as_str().is_none_or(|s| !s.trim().is_empty())) {
        d.crop = crop_of(v);
        let sized = size.iter().all(|x| x.is_finite() && *x > 0.0);
        d.unreadable |= d.crop.is_none() || turn_unreadable || !sized;
        if d.crop.is_none() {
            not_imported.insert("Crop (unreadable values)", ());
        } else if turn_unreadable {
            // the crop is placed on the turned picture: without the turn it would land somewhere else
            d.crop = None;
            not_imported.insert("Crop (rotation unreadable)", ());
        } else if !sized {
            // the crop is in pixels of the stored image: without its size there is no rectangle
            not_imported.insert("Crop (image size unknown)", ());
        }
    }
    d.aspect = layers.own("ZCROPASPECTRATIONAME").and_then(Value::as_str).map(str::to_string);
    if let Some(own) = layers.changed("ZWHITEBALANCE") {
        // (Capture One names a rendered file's format in place of a camera: no raw channels to balance)
        let raw = !camera.1.is_empty();
        let make = Some(camera.0).filter(|m| !m.is_empty());
        let entry = raw.then(|| lcc_camdb::find(make, camera.1)).flatten().filter(|e| lcc_raw::color::has_matrix(&e.color_data()));
        let white = (|| {
            let (temp, tint) = kelvin(entry.as_ref(), gains(own)?)?;
            let (as_shot_temp, as_shot_tint) = kelvin(entry.as_ref(), layers.default("ZWHITEBALANCE").and_then(gains)?)?;
            Some(White { temp, tint, as_shot_temp, as_shot_tint })
        })();
        match white.filter(|_| raw) {
            Some(w) => d.white = Some(w),
            None if !raw => {
                not_imported.insert("White Balance (not a raw file)", ());
            }
            None => {
                not_imported.insert("White Balance (unreadable values)", ());
                d.unreadable = true;
            }
        }
    }
    // the columns brought across: never reported
    let mut handled: HashSet<&str> = HashSet::new();
    for s in SLIDERS {
        d.unreadable |= layers.effective(s.column).is_some_and(|v| number_of(v).is_none());
        if let Some(v) = layers.effective(s.column).and_then(number_of) {
            if slider_is_set(v) {
                match (v < 0.0, s.positive) {
                    (true, _) => {
                        d.sliders.insert(format!("{}.{}", s.group, s.name), (v * s.negative).clamp(-100.0, 100.0));
                    }
                    (false, Some(factor)) => {
                        d.sliders.insert(format!("{}.{}", s.group, s.name), (v * factor).clamp(-100.0, 100.0));
                    }
                    (false, None) => {
                        not_imported.insert(s.positive_name, ());
                    }
                }
            }
            handled.insert(s.column);
        }
    }
    // Saturation: what it becomes depends on the file ([`partial_for`]), so the value is kept as stored
    d.unreadable |= layers.effective("ZSATURATION").is_some_and(|v| number_of(v).is_none());
    if let Some(v) = layers.effective("ZSATURATION").and_then(number_of) {
        d.saturation = Some(v.clamp(-100.0, 100.0)).filter(|v| slider_is_set(*v));
        handled.insert("ZSATURATION");
    }
    // the film curve of a raw (its file name is the stem of the base curve file); a rendered file has none, and its
    // column stays in the report when the variant changes it
    if !camera.1.is_empty()
        && let Some(v) = layers.effective("ZFILMCURVE")
    {
        match film_curve_stem(v) {
            Ok(stem) => {
                d.film_curve_own = stem.is_some() && layers.changed("ZFILMCURVE").is_some();
                if d.film_curve_own {
                    d.film_curve_default = layers.default("ZFILMCURVE").and_then(|v| film_curve_stem(v).ok().flatten());
                }
                d.film_curve = stem;
            }
            Err(()) => d.film_curve_unreadable = true,
        }
        handled.insert("ZFILMCURVE");
    }
    for (column, channel) in CURVES {
        // (an empty text is no curve)
        let stored = layers.changed(column).filter(|v| v.as_str().is_none_or(|s| !s.trim().is_empty()));
        d.unreadable |= stored.is_some_and(|v| curve_of(v).is_none());
        if let Some(points) = layers.changed(column).and_then(curve_of) {
            if !points.is_empty() {
                d.curves.insert((*channel).to_string(), points);
            }
            handled.insert(column);
        }
    }
    // the Levels columns have lines of their own in the report (values that can't be read, points too close, local
    // layers), never a tool's
    match levels_of(layers) {
        Some(levels) => d.levels = levels,
        None => d.levels_unreadable = true,
    }
    handled.extend(LEVELS);
    // (which of two adjustment layers counts isn't known, so what one leaves at its default says nothing)
    d.unreadable |= d.levels_unreadable || d.film_curve_unreadable || layers.extra_adjustment;
    d.levels_too_close = d.levels.values().any(|[black, _, white, ..]| (white - black).abs() < lcc_develop::LEVELS_MIN_GAP);
    let columns: HashSet<&String> = layers.adjustment.keys().chain(layers.styles.iter().flat_map(|(_, s)| s.keys())).collect();
    for column in columns {
        if let Some(tool) = tool_of(column)
            && !handled.contains(column.as_str())
            && layers.changed(column).is_some()
        {
            not_imported.insert(tool, ());
        }
    }
    if layers.extra_adjustment {
        not_imported.insert("Second adjustment layer", ());
    }
    if layers.styles_left_out {
        not_imported.insert("Style layers past the 64th", ());
        d.unreadable = true;
    }
    if layers.local > 0 {
        not_imported.insert("Local adjustment layers", ());
    }
    if layers.local_levels > 0 {
        not_imported.insert("Levels (local adjustments)", ());
    }
    d.not_imported = not_imported.into_keys().map(str::to_string).collect();
    d
}

impl CaptureOneDevelop {
    /// Whether there is nothing to apply: a variant with nothing but its camera's orientation keeps the settings
    /// the import gives any photo.
    pub fn is_empty(&self) -> bool {
        self.exposure.is_none()
            && self.sliders.is_empty()
            && self.saturation.is_none()
            && self.curves.is_empty()
            && self.levels.is_empty()
            && self.flip.is_none()
            && self.crop.is_none()
            && self.white.is_none()
            && self.film_curve.is_none()
            && (self.rotation - self.camera_rotation).abs() < 1e-9
    }
}

/// What an exposure of Capture One's counts as on a rendered file (TIFF, JPEG, …): measured against Capture One's own
/// exports, the app's Exposure matches Capture One's when Capture One's value is multiplied by 1.17 (the best factor
/// was 1.14 to 1.21 over the range). A raw's exposure is taken as it is.
pub const RENDERED_EXPOSURE_FACTOR: f64 = 1.17;
/// A rendered file's exposure above this many EV (Capture One's value) is only approximated: Capture One's highlight
/// shoulder isn't reproduced, so the result brightens highlights more than Capture One does. (On a raw the remaining
/// difference is small and isn't reported.)
/// reproduced, so the result brightens highlights more than Capture One does.
pub const EXPOSURE_SHOULDER_EV: f64 = 0.5;

/// Whether an exposure of Capture One's is above [`EXPOSURE_SHOULDER_EV`].
pub fn exposure_is_approximate(ev: f64) -> bool {
    ev.is_finite() && ev > EXPOSURE_SHOULDER_EV
}

/// What the report names for a positive Saturation that isn't imported (on a rendered file).
pub const SATURATION_POSITIVE_RENDERED: &str = "Saturation (positive values)";

/// Which of a variant's imported settings are only approximate, for the import report's counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Approximate {
    /// A negative Highlight: close to the app's own, but strong values stay lighter in very bright areas.
    pub highlight: bool,
    /// A positive Shadow, imported at twice its value (held to the app's range): strong lifts stay darker than in
    /// Capture One.
    pub shadow: bool,
    /// A positive Saturation on a raw, imported as Vibrance.
    pub saturation_as_vibrance: bool,
    /// A negative Saturation on a rendered file: the most saturated colours don't darken as they do in Capture One.
    pub saturation_rendered: bool,
}

/// What of `d` is approximate on a file that is (`rendered`) or isn't a rendered file ([`partial_for`]).
pub fn approximate(d: &CaptureOneDevelop, rendered: bool) -> Approximate {
    Approximate {
        highlight: d.sliders.contains_key("light.highlights"),
        shadow: d.sliders.get("light.shadows").is_some_and(|v| *v > 0.0),
        saturation_as_vibrance: !rendered && d.saturation.is_some_and(|v| v > 0.0),
        saturation_rendered: rendered && d.saturation.is_some_and(|v| v < 0.0),
    }
}

/// The partial develop settings (the app's names) for `d` on a photo developed for `target`, whose as-shot white
/// balance the app read from the file (`as_shot`, Kelvin and tint, when known), with what couldn't be applied.
pub fn partial(d: &CaptureOneDevelop, target: crate::crs::Target, as_shot: Option<(f64, f64)>) -> (Value, Vec<String>) {
    partial_for(d, target, as_shot, false)
}

/// [`partial`] for a photo that may be a rendered file (`rendered`: not a raw, so its exposure is converted by
/// [`RENDERED_EXPOSURE_FACTOR`]).
pub fn partial_for(d: &CaptureOneDevelop, target: crate::crs::Target, as_shot: Option<(f64, f64)>, rendered: bool) -> (Value, Vec<String>) {
    let mut out = serde_json::Map::new();
    let mut skipped = d.not_imported.clone();
    if let Some(ev) = d.exposure {
        let ev = if rendered { ev * RENDERED_EXPOSURE_FACTOR } else { ev };
        out.insert("light".into(), json!({"exposure": ev.clamp(-5.0, 5.0)}));
    }
    // (only the sliders this import reads, so that nothing is written that [`reset_to_baseline`] doesn't know)
    for s in SLIDERS {
        let Some(v) = d.sliders.get(&format!("{}.{}", s.group, s.name)).filter(|v| v.is_finite()) else { continue };
        if let Some(m) = group(&mut out, s.group) {
            m.insert(s.name.to_string(), json!(v.clamp(-100.0, 100.0)));
        }
    }
    // Saturation: negative one to one; positive as Vibrance on a raw, and not imported on a rendered file
    if let Some(v) = d.saturation.filter(|v| v.is_finite()) {
        let mapped = match (v < 0.0, rendered) {
            (true, _) => Some(("saturation", v.max(-100.0))),
            (false, false) => Some(("vibrance", vibrance_for_saturation(v))),
            (false, true) => None,
        };
        match mapped {
            Some((name, value)) => {
                if let Some(m) = group(&mut out, "color") {
                    m.insert(name.to_string(), json!(value));
                }
            }
            None => skipped.push(SATURATION_POSITIVE_RENDERED.into()),
        }
    }
    for (channel, points) in &d.curves {
        if !lcc_develop::PointCurves::CHANNELS.contains(&channel.as_str()) || points.len() > lcc_develop::MAX_CURVE_POINTS {
            continue;
        }
        let points: Vec<Value> = points.iter().map(|[x, y]| json!({"x": x.clamp(0.0, 1.0), "y": y.clamp(0.0, 1.0)})).collect();
        if let Some(m) = group(&mut out, "curve") {
            m.insert(channel.clone(), Value::Array(points));
        }
    }
    for (channel, [black, midtone, white, out_black, out_white]) in &d.levels {
        if !lcc_develop::Levels::CHANNELS.contains(&channel.as_str()) {
            continue;
        }
        if let Some(m) = group(&mut out, "levels") {
            m.insert(channel.clone(), json!({"black": black, "midtone": midtone, "white": white, "out_black": out_black, "out_white": out_white}));
        }
    }
    if let Some(w) = d.white {
        use crate::crs::Target;
        let wb = match target {
            Target::RawAbsolute => {
                // Capture One's change from as shot, on the app's own as-shot white when it read the file: a white
                // left as shot stays exactly as shot whatever matrices either side uses
                let (temp, tint) = match as_shot {
                    Some((t0, tint0)) if t0 > 0.0 => {
                        let mired = 1e6 / t0 + (1e6 / w.temp - 1e6 / w.as_shot_temp);
                        (if mired > 0.0 { 1e6 / mired } else { w.temp }, tint0 + (w.tint - w.as_shot_tint))
                    }
                    _ => (w.temp, w.tint),
                };
                Some(json!({"mode": "custom", "temp": temp.clamp(2000.0, 50000.0), "tint": tint.clamp(-150.0, 150.0), "scale": "kelvin"}))
            }
            Target::RawRelative => lcc_pipeline::local::kelvin_to_legacy(w.temp, w.tint, (w.as_shot_temp, w.as_shot_tint))
                .map(|(t, tint)| json!({"mode": "custom", "temp": t.clamp(2000.0, 50000.0), "tint": tint.clamp(-150.0, 150.0)})),
            Target::Rendered | Target::Any => None,
        };
        match wb {
            Some(wb) => {
                out.insert("wb".into(), wb);
            }
            None => skipped.push("White Balance (not a raw file)".into()),
        }
    }
    geometry(d, &mut out, &mut skipped);
    skipped.sort();
    skipped.dedup();
    (Value::Object(out), skipped)
}

/// Puts one setting of the first argument back to its value in the second.
type Reset = fn(&mut DevelopSettings, &DevelopSettings);

/// Every develop setting this import writes, by its path in the partial settings, with how to put it back: what
/// [`partial_for`] can put in its output, and the profile the import gives a raw with a film curve
/// (`crate::lightroom_map`). A test holds [`partial_for`] to this list.
const WRITTEN: &[(&str, Reset)] = &[
    ("light.exposure", |s, b| s.light.exposure = b.light.exposure),
    ("light.brightness", |s, b| s.light.brightness = b.light.brightness),
    ("light.highlights", |s, b| s.light.highlights = b.light.highlights),
    ("light.shadows", |s, b| s.light.shadows = b.light.shadows),
    ("color.saturation", |s, b| s.color.saturation = b.color.saturation),
    ("color.vibrance", |s, b| s.color.vibrance = b.color.vibrance),
    ("curve.master", |s, b| s.curve.master.clone_from(&b.curve.master)),
    ("curve.red", |s, b| s.curve.red.clone_from(&b.curve.red)),
    ("curve.green", |s, b| s.curve.green.clone_from(&b.curve.green)),
    ("curve.blue", |s, b| s.curve.blue.clone_from(&b.curve.blue)),
    ("levels.master", |s, b| s.levels.master = b.levels.master),
    ("levels.red", |s, b| s.levels.red = b.levels.red),
    ("levels.green", |s, b| s.levels.green = b.levels.green),
    ("levels.blue", |s, b| s.levels.blue = b.levels.blue),
    ("wb", |s, b| s.wb = b.wb),
    ("orientation", |s, b| s.orientation = b.orientation),
    ("crop.geometry", |s, b| s.crop.geometry = b.crop.geometry),
    ("crop.aspect", |s, b| s.crop.aspect = b.crop.aspect),
    ("crop.flip_h", |s, b| s.crop.flip_h = b.crop.flip_h),
    ("crop.flip_v", |s, b| s.crop.flip_v = b.crop.flip_v),
    ("profile.camera", |s, b| s.profile.camera.clone_from(&b.profile.camera)),
    ("profile.base_curve", |s, b| s.profile.base_curve.clone_from(&b.profile.base_curve)),
];

/// `current` with every setting this import can write ([`WRITTEN`]) as it is in `baseline`, and everything else
/// (masks, spots, the other sliders, a camera profile chosen in the app) as it is. Updating a photo from the catalog starts from this, so that a setting
/// reset in Capture One since the last import goes back to the default.
pub(crate) fn reset_to_baseline(current: &DevelopSettings, baseline: &DevelopSettings) -> DevelopSettings {
    let mut out = current.clone();
    for (_, reset) in WRITTEN {
        reset(&mut out, baseline);
    }
    // the import only ever sets the app's own colour with a base curve (a film curve): any other profile was chosen here
    if !(current.profile.camera == "lc" && !current.profile.base_curve.is_empty()) {
        out.profile.camera.clone_from(&current.profile.camera);
        out.profile.base_curve.clone_from(&current.profile.base_curve);
    }
    out
}

/// The settings group `name` in `out`, made when missing.
fn group<'a>(out: &'a mut serde_json::Map<String, Value>, name: &str) -> Option<&'a mut serde_json::Map<String, Value>> {
    out.entry(name.to_string()).or_insert_with(|| json!({})).as_object_mut()
}

/// The aspect `ZCROPASPECTRATIONAME` names (`16x9`, `1x1 (Square)`), turned to the crop's shape; `None` for
/// Original, Unconstrained and anything else.
fn aspect_of(name: &str, portrait: bool) -> Option<(u32, u32)> {
    let ratio = name.split_whitespace().next()?;
    let (a, b) = ratio.split_once(['x', 'X', ':'])?;
    let (a, b): (u32, u32) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    if a == 0 || b == 0 || a > 10_000 || b > 10_000 {
        return None;
    }
    Some(if portrait == (a > b) { (b, a) } else { (a, b) })
}

/// Orientation, straighten angle, crop and flips.
fn geometry(d: &CaptureOneDevelop, out: &mut serde_json::Map<String, Value>, skipped: &mut Vec<String>) {
    let turn = ROTATION_SIGN * d.rotation;
    let quarters = (turn / 90.0).round();
    let angle = turn - 90.0 * quarters;
    let whole = (quarters as i64).rem_euclid(4) as u8;
    let camera = ((ROTATION_SIGN * d.camera_rotation / 90.0).round() as i64).rem_euclid(4) as u8;
    let user = (i64::from(whole) - i64::from(camera)).rem_euclid(4) as u8;
    if user != 0
        && let Ok(o) = serde_json::to_value(Orientation::from_parts(false, user))
    {
        out.insert("orientation".into(), o);
    }
    let mut crop = serde_json::Map::new();
    match d.flip {
        None => {}
        Some(1) => {
            crop.insert("flip_h".into(), json!(true));
        }
        Some(2) => {
            crop.insert("flip_v".into(), json!(true));
        }
        Some(_) => skipped.push("Flip".into()),
    }
    let [w, h] = d.size;
    let rect = match d.crop {
        Some([cx, cy, cw, ch]) if w > 0.0 && h > 0.0 => {
            // the crop's centre goes through the whole orientation into the shown frame, then the straighten turn
            let o = Orientation::from_parts(false, whole);
            let (ow, oh) = if o.swaps_axes() { (h, w) } else { (w, h) };
            let (u, v) = o.map(cx, cy, w, h);
            let c = Affine::rotate_about(angle.to_radians(), Point::new(ow / 2.0, oh / 2.0)).apply(Point::new(u, v));
            let r = [(c.x - cw / 2.0) / ow, (c.y - ch / 2.0) / oh, (c.x + cw / 2.0) / ow, (c.y + ch / 2.0) / oh].map(|v| v.clamp(0.0, 1.0));
            if r[2] - r[0] > 1e-4 && r[3] - r[1] > 1e-4 {
                // (its width and height are pixels of the shown frame: taller than wide is a portrait crop)
                Some((r, ch > cw))
            } else {
                skipped.push("Crop (outside the image)".into());
                None
            }
        }
        _ => None,
    };
    if rect.is_some() || angle.abs() > 1e-6 {
        let r = rect.map_or([0.0, 0.0, 1.0, 1.0], |(r, _)| r);
        crop.insert("geometry".into(), json!({"rect": {"x0": r[0], "y0": r[1], "x1": r[2], "y1": r[3]}, "angle": angle}));
    }
    if let (Some((_, portrait)), Some(name)) = (rect, d.aspect.as_deref())
        && let Some((a, b)) = aspect_of(name, portrait)
    {
        crop.insert("aspect".into(), json!([a, b]));
    }
    if !crop.is_empty() {
        out.insert("crop".into(), Value::Object(crop));
    }
}

#[cfg(test)]
#[path = "capture_one_develop_tests.rs"]
mod tests;
