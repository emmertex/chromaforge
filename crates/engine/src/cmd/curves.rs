//! Tone-curve commands: reset a channel or the whole curve; point-curve presets (built-in Linear /
//! Medium / Strong Contrast plus the user's, saved with the library preferences, imported and
//! exported as small JSON files).
//!
//! With `mask: id` the point-curve commands (`develop.curve`, `curve.reset`, `curve.presets`,
//! `curve.applyPreset`, `curve.savePreset`) work on that mask's local Curve instead of the photo's
//! Tone Curve: the same channels without the parametric curve, and the same presets.

use std::collections::HashSet;

use lcc_develop::{DevelopSettings, PointChannel, PointCurves, ToneCurve};
use lcc_geom::Point;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    CommandSpec, MAX_USER_LIST_ENTRIES, NameFault, always, bad, cmd, has_active, name_fault, name_key, name_param, paths_param, read_file_capped,
    same_name, save_prefs_or_restore, str_list_opt, str_param,
};
use crate::{Result, Session};

/// What `curve.reset` can put back: the whole Tone Curve, its four point curves, its parametric part or one
/// point channel.
enum ResetTarget {
    All,
    Point,
    Parametric,
    Channel(PointChannel),
}

fn reset_target(name: &str) -> Option<ResetTarget> {
    match name {
        "all" => Some(ResetTarget::All),
        "point" => Some(ResetTarget::Point),
        "parametric" => Some(ResetTarget::Parametric),
        other => PointChannel::parse(other).map(ResetTarget::Channel),
    }
}

/// The names `curve.reset` accepts: for the photo's Tone Curve, or (`mask`) for a mask's local Curve, which has no
/// parametric part.
pub fn reset_channels(mask: bool) -> Vec<&'static str> {
    let mut v = vec!["all", "point"];
    if !mask {
        v.push("parametric");
    }
    v.extend(PointChannel::names());
    v
}

/// `c` with `channel` back at its default: `all` (the whole Tone Curve, incl. Refine Saturation),
/// `point` (the four point curves), `parametric` (region sliders and splits) or one point channel.
pub fn reset_channel(c: &mut ToneCurve, channel: &str) -> std::result::Result<(), String> {
    let d = ToneCurve::default();
    match reset_target(channel) {
        Some(ResetTarget::All) => *c = d,
        Some(ResetTarget::Point) => {
            c.master.clear();
            c.red.clear();
            c.green.clear();
            c.blue.clear();
        }
        Some(ResetTarget::Parametric) => {
            (c.highlights, c.lights, c.darks, c.shadows) = (d.highlights, d.lights, d.darks, d.shadows);
            (c.split_shadows, c.split_mid, c.split_highlights) = (d.split_shadows, d.split_mid, d.split_highlights);
        }
        Some(ResetTarget::Channel(ch)) => c.point_channel_mut(ch).clear(),
        None => return Err(format!("unknown channel `{channel}` (one of {})", reset_channels(false).join(", "))),
    }
    Ok(())
}

/// A mask's local Curve `c` with `channel` linear again: `all` (also `point`) or one channel.
pub fn reset_points(c: &mut PointCurves, channel: &str) -> std::result::Result<(), String> {
    match reset_target(channel) {
        Some(ResetTarget::All | ResetTarget::Point) => *c = PointCurves::default(),
        Some(ResetTarget::Channel(ch)) => c.points_of_mut(ch).clear(),
        Some(ResetTarget::Parametric) | None => {
            return Err(format!("unknown channel `{channel}` for a mask's curve (one of {})", reset_channels(true).join(", ")));
        }
    }
    Ok(())
}

/// The `mask` parameter of the point-curve commands: the id of the mask whose local Curve they work
/// on, `None` (the photo's Tone Curve) when absent or null.
pub(crate) fn mask_param(p: &Value, c: &str) -> Result<Option<u32>> {
    match p.get("mask") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().and_then(|v| u32::try_from(v).ok()).map(Some).ok_or_else(|| bad(c, "`mask` must be a mask id")),
    }
}

/// Mask `mask`'s local Curve in `d`.
pub(crate) fn mask_curve_mut<'a>(d: &'a mut DevelopSettings, mask: u32, c: &str) -> Result<&'a mut PointCurves> {
    d.masks.iter_mut().find(|m| m.id == mask).map(|m| &mut m.curve).ok_or_else(|| bad(c, format!("no mask {mask} on this photo")))
}

/// The point curves a command with `mask` reads: the mask's local Curve, or the photo's Tone Curve's.
fn points_of(d: &DevelopSettings, mask: Option<u32>, c: &str) -> Result<PointCurves> {
    match mask {
        Some(m) => d.masks.iter().find(|x| x.id == m).map(|x| x.curve.clone()).ok_or_else(|| bad(c, format!("no mask {m} on this photo"))),
        None => Ok(d.curve.points()),
    }
}

/// The `channel` parameter of the point-curve commands (`curve.reset`: default `all`; `develop.curve`: default
/// `master`): absent / null is `default`; anything but a text is an error (a number or a bool silently standing for a
/// channel, or resetting the whole curve, is worse than a refusal).
pub(crate) fn channel_param<'a>(p: &'a Value, c: &str, default: &'a str) -> Result<&'a str> {
    match p.get("channel") {
        None | Some(Value::Null) => Ok(default),
        Some(Value::String(s)) => Ok(s),
        Some(other) => Err(bad(c, format!("`channel` must be a channel name (a text), not {other}"))),
    }
}

fn reset(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "curve.reset";
    let id = s.active().ok_or_else(|| bad(C, "no active photo"))?;
    let channel = channel_param(p, C, "all")?;
    let mask = mask_param(p, C)?;
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    let what = match mask {
        Some(m) => {
            reset_points(mask_curve_mut(&mut d, m, C)?, channel).map_err(|e| bad(C, e))?;
            "Mask Curve"
        }
        None => {
            reset_channel(&mut d.curve, channel).map_err(|e| bad(C, e))?;
            "Tone Curve"
        }
    };
    let label = if channel == "all" { format!("Reset {what}") } else { format!("Reset {what} ({channel})") };
    s.set_develop(id, d, &label)?;
    Ok(json!({"channel": channel}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "curve.reset",
            "Reset Tone Curve",
            [],
            None,
            "{channel?: all|point|parametric|master|rgb|luma|red|green|blue (default all; rgb and luma are master; anything but a text is refused), mask?: id}: the active photo's tone curve (or one channel) back to linear; with `mask`, that mask's local Curve (no parametric part)",
            has_active,
            reset
        ),
        cmd!(
            query "curve.presets",
            "Point Curve Presets",
            [],
            None,
            "{mask?: id} → {presets: [{name, master, red, green, blue: [[x,y],...], builtin?}], current: name of the preset the active photo's point curves (or that mask's local Curve) match, or null}",
            always,
            list_cmd
        ),
        cmd!(
            "curve.applyPreset",
            "Apply Point Curve Preset",
            [],
            None,
            "{name, mask?: id}: sets the active photo's point curves (all four channels; the parametric curve stays), or with `mask` that mask's local Curve",
            has_active,
            apply_preset
        ),
        cmd!(
            "curve.savePreset",
            "Save Point Curve Preset",
            [],
            None,
            "{name, mask?: id}: the active photo's point curves (or that mask's local Curve) under a name (replaces a user preset of that name; built-in names are reserved), saved with the library",
            has_active,
            save_preset
        ),
        cmd!(
            "curve.deletePreset",
            "Delete Point Curve Preset",
            [],
            None,
            "{name}: a user preset (built-ins can't be deleted)",
            always,
            delete_preset
        ),
        cmd!(
            "curve.importPresets",
            "Import Point Curve Presets",
            [],
            None,
            "{path | paths: [file]}: .lccurve JSON files ({format, version, presets: [...]}, an array of presets, or one preset; at most 8 MB, 500 presets, 256 points a curve, names of 120 characters without control characters); same-named user presets are replaced (names compare ignoring case, accented letters included); one preset that can't be read doesn't cost the others → {imported: [name], replaced: [name: a preset the library already had], failed: [[file, error]], dropped: [{file, index, name, kind, reason}], adjusted: {pointsClamped, pointsMerged, pointsNonFinite, curvesCleared}, ignoredKeys: [[file, key]: of the presets that were kept]}; an error when no file gave a preset",
            always,
            import_presets
        ),
        cmd!(
            "curve.exportPresets",
            "Export Point Curve Presets",
            [],
            None,
            "{path, names?: [name] (default: every user preset)}: writes a .lccurve JSON file → {path, count, unmatched: [names no preset has], skipped: [{name, kind, reason}: presets an import would refuse (linear, a name too long), left out]}",
            always,
            export_presets
        ),
    ]
}
// ---------------------------------------------------------------- point-curve presets

/// File extension of exported curve presets (JSON).
pub const CURVE_PRESET_EXT: &str = "lccurve";
/// `format` tag of an exported curve-preset file.
const FILE_FORMAT: &str = crate::legacy::CURVE_PRESETS_FORMAT;
/// `version` of the exported curve-preset file; a file of a newer version is refused, not half-read.
const FILE_VERSION: u64 = 1;
/// Most user presets kept (saved or imported); the rest of an import is reported, not stored. The cap every named list
/// shares ([`MAX_USER_LIST_ENTRIES`]).
pub const MAX_USER_PRESETS: usize = MAX_USER_LIST_ENTRIES;
/// Most points one channel of a preset may carry (the curve editor's own limit is far lower).
pub const MAX_POINTS_PER_CURVE: usize = 256;
/// Longest name of a preset saved or imported, in characters.
pub const MAX_PRESET_NAME_CHARS: usize = 120;
/// Largest curve-preset file read.
const MAX_FILE_BYTES: u64 = 8 << 20;

const LINEAR: &str = "Linear";
const MEDIUM_CONTRAST: &str = "Medium Contrast";
const STRONG_CONTRAST: &str = "Strong Contrast";
/// The names of the built-in presets (reserved).
const BUILTIN_NAMES: [&str; 3] = [LINEAR, MEDIUM_CONTRAST, STRONG_CONTRAST];

/// A named set of point curves (master + red/green/blue, points in 0..1; empty = linear).
/// Built-ins ship with the app; the user's are saved with the library preferences.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CurvePreset {
    pub name: String,
    pub master: Vec<[f64; 2]>,
    pub red: Vec<[f64; 2]>,
    pub green: Vec<[f64; 2]>,
    pub blue: Vec<[f64; 2]>,
    /// Built-in presets can't be deleted or overwritten (never stored).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub builtin: bool,
}

/// What [`normalize`] changed (counted, so an import can say so).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Normalized {
    /// Points with a NaN / infinite coordinate, dropped.
    pub non_finite: usize,
    /// Points moved into 0..1.
    pub clamped: usize,
    /// Points dropped for sharing an x (within 1e-6) with the point before them; the earlier one stays.
    pub merged: usize,
    /// Curves that had points but fewer than two usable ones: they became linear.
    pub cleared: usize,
}

impl Normalized {
    fn add(&mut self, o: Normalized) {
        self.non_finite += o.non_finite;
        self.clamped += o.clamped;
        self.merged += o.merged;
        self.cleared += o.cleared;
    }
}

/// Points clamped to 0..1, sorted by x, duplicates in x dropped; a linear curve becomes empty. With what changed.
///
/// Thresholds (pinned in the tests): an x within `< 1e-6` of the one before is a duplicate (exactly 1e-6 is not),
/// fewer than two points is linear, and so is a curve whose every point has `|x - y| < 1e-9`.
fn normalize_counted(v: &[[f64; 2]]) -> (Vec<[f64; 2]>, Normalized) {
    let mut n = Normalized::default();
    let mut out: Vec<[f64; 2]> = Vec::new();
    for p in v {
        if !(p[0].is_finite() && p[1].is_finite()) {
            n.non_finite += 1;
            continue;
        }
        let q = [p[0].clamp(0.0, 1.0), p[1].clamp(0.0, 1.0)];
        if q != *p {
            n.clamped += 1;
        }
        out.push(q);
    }
    out.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let kept = out.len();
    out.dedup_by(|a, b| (a[0] - b[0]).abs() < 1e-6);
    n.merged = kept - out.len();
    if out.len() < 2 {
        n.cleared = usize::from(!v.is_empty());
        out.clear();
    } else if out.iter().all(|p| (p[0] - p[1]).abs() < 1e-9) {
        out.clear();
    }
    (out, n)
}

fn normalize(v: &[[f64; 2]]) -> Vec<[f64; 2]> {
    normalize_counted(v).0
}

fn from_points(v: &[Point]) -> Vec<[f64; 2]> {
    normalize(&v.iter().map(|p| [p.x, p.y]).collect::<Vec<_>>())
}

fn to_points(v: &[[f64; 2]]) -> Vec<Point> {
    normalize(v).iter().map(|p| Point::new(p[0], p[1])).collect()
}

impl CurvePreset {
    /// The point curves of `c` under `name`.
    pub fn from_curve(name: &str, c: &ToneCurve) -> CurvePreset {
        CurvePreset::from_points(name, &c.points())
    }
    /// The point curves `c` (a mask's local Curve) under `name`.
    pub fn from_points(name: &str, c: &PointCurves) -> CurvePreset {
        CurvePreset {
            name: name.into(),
            master: from_points(&c.master),
            red: from_points(&c.red),
            green: from_points(&c.green),
            blue: from_points(&c.blue),
            builtin: false,
        }
    }
    /// Set the four point curves of `c` (the parametric curve and Refine Saturation stay).
    pub fn apply(&self, c: &mut ToneCurve) {
        let mut p = c.points();
        self.apply_points(&mut p);
        c.set_points(p);
    }
    /// Set the four point curves `c` (a mask's local Curve).
    pub fn apply_points(&self, c: &mut PointCurves) {
        c.master = to_points(&self.master);
        c.red = to_points(&self.red);
        c.green = to_points(&self.green);
        c.blue = to_points(&self.blue);
    }
    /// Does `c` carry exactly this preset's point curves?
    pub fn matches(&self, c: &ToneCurve) -> bool {
        self.matches_points(&c.points())
    }
    /// Do the point curves `c` (a mask's local Curve) match this preset's?
    pub fn matches_points(&self, c: &PointCurves) -> bool {
        let same = |a: &[[f64; 2]], b: &[Point]| {
            let (a, b) = (normalize(a), from_points(b));
            a.len() == b.len() && a.iter().zip(&b).all(|(p, q)| (p[0] - q[0]).abs() < 1e-6 && (p[1] - q[1]).abs() < 1e-6)
        };
        same(&self.master, &c.master) && same(&self.red, &c.red) && same(&self.green, &c.green) && same(&self.blue, &c.blue)
    }
    fn is_linear(&self) -> bool {
        [&self.master, &self.red, &self.green, &self.blue].iter().all(|v| normalize(v).is_empty())
    }
}

/// The presets that ship with the app: a linear curve and two symmetric S-curves (our own
/// values: the quarter-tones pulled 0.05 / 0.11 towards the ends, midpoint fixed).
pub fn builtin_presets() -> Vec<CurvePreset> {
    let s = |name: &str, master: Vec<[f64; 2]>| CurvePreset { name: name.into(), master, builtin: true, ..Default::default() };
    vec![
        s(LINEAR, Vec::new()),
        s(MEDIUM_CONTRAST, vec![[0.0, 0.0], [0.25, 0.2], [0.5, 0.5], [0.75, 0.8], [1.0, 1.0]]),
        s(STRONG_CONTRAST, vec![[0.0, 0.0], [0.25, 0.14], [0.5, 0.5], [0.75, 0.86], [1.0, 1.0]]),
    ]
}

/// Built-in presets, then the user's.
pub fn all_presets(s: &Session) -> Vec<CurvePreset> {
    let mut v = builtin_presets();
    v.extend(s.curve_presets.iter().cloned());
    v
}

/// Name of the preset whose point curves `c` carries (built-ins first), if any.
pub fn matching_preset(s: &Session, c: &ToneCurve) -> Option<String> {
    matching_points_preset(s, &c.points())
}

/// Name of the preset the point curves `c` (a mask's local Curve) match (built-ins first), if any.
pub fn matching_points_preset(s: &Session, c: &PointCurves) -> Option<String> {
    all_presets(s).into_iter().find(|p| p.matches_points(c)).map(|p| p.name)
}

/// Is `name` a built-in's (the shared name comparison, [`same_name`])?
fn is_builtin_name(name: &str) -> bool {
    BUILTIN_NAMES.iter().any(|n| same_name(n, name))
}

/// The list already holds [`MAX_USER_PRESETS`] presets and the name is not one of them.
#[derive(Debug, PartialEq, Eq)]
struct ListFull;

/// Add or replace (the same name, [`same_name`]) a user preset: was one replaced? The one place a preset enters the
/// list, so the cap is checked here once: a new name past [`MAX_USER_PRESETS`] is [`ListFull`] and changes nothing
/// (replacing one needs no room).
fn upsert(s: &mut Session, p: CurvePreset) -> std::result::Result<bool, ListFull> {
    if let Some(at) = s.curve_presets.iter().position(|x| same_name(&x.name, &p.name)) {
        if let Some(x) = s.curve_presets.get_mut(at) {
            *x = p;
        }
        return Ok(true);
    }
    if s.curve_presets.len() >= MAX_USER_PRESETS {
        return Err(ListFull);
    }
    s.curve_presets.push(p);
    Ok(false)
}

/// The preset list and the name of the one the active photo's point curves (or, with `mask`, that mask's local Curve)
/// match, or null.
fn list(s: &Session, mask: Option<u32>, c: &str) -> Result<Value> {
    let current = match (s.active(), mask) {
        (Some(id), mask) => matching_points_preset(s, &points_of(&s.develop_of(id).unwrap_or_default(), mask, c)?),
        (None, Some(_)) => return Err(bad(c, "no active photo")),
        (None, None) => None,
    };
    Ok(json!({"presets": all_presets(s), "current": current}))
}

fn list_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "curve.presets";
    let mask = mask_param(p, C)?;
    list(s, mask, C)
}

fn apply_preset(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "curve.applyPreset";
    let name = name_param(p, C)?;
    let mask = mask_param(p, C)?;
    let preset = all_presets(s).into_iter().find(|x| same_name(&x.name, &name)).ok_or_else(|| bad(C, format!("no curve preset `{name}`")))?;
    let id = s.active().ok_or_else(|| bad(C, "no active photo"))?;
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    let label = match mask {
        Some(m) => {
            preset.apply_points(mask_curve_mut(&mut d, m, C)?);
            format!("Mask Curve: {}", preset.name)
        }
        None => {
            preset.apply(&mut d.curve);
            format!("Point Curve: {}", preset.name)
        }
    };
    s.set_develop(id, d, &label)?;
    Ok(json!({"name": preset.name}))
}

fn save_preset(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "curve.savePreset";
    let name = name_param(p, C)?;
    if is_builtin_name(&name) {
        return Err(bad(C, format!("`{name}` is a built-in preset: choose another name")));
    }
    match name_refusal(&name) {
        None => {}
        Some(PresetDrop::NameTooLong) => return Err(bad(C, format!("the name is longer than {MAX_PRESET_NAME_CHARS} characters"))),
        Some(other) => return Err(bad(C, format!("the {other}"))),
    }
    let mask = mask_param(p, C)?;
    let id = s.active().ok_or_else(|| bad(C, "no active photo"))?;
    let preset = CurvePreset::from_points(&name, &points_of(&s.develop_of(id).unwrap_or_default(), mask, C)?);
    if preset.is_linear() {
        return Err(bad(C, "the point curve is linear: shape it first"));
    }
    let before = s.curve_presets.clone();
    upsert(s, preset).map_err(|ListFull| bad(C, format!("at most {MAX_USER_PRESETS} presets can be saved: delete one first")))?;
    save_prefs_or_restore(s, |s| &mut s.curve_presets, before)?;
    list(s, mask, C)
}

fn delete_preset(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "curve.deletePreset";
    let name = name_param(p, C)?;
    if is_builtin_name(&name) {
        return Err(bad(C, "built-in presets can't be deleted"));
    }
    let before = s.curve_presets.clone();
    s.curve_presets.retain(|x| !same_name(&x.name, &name));
    if before.len() == s.curve_presets.len() {
        return Err(bad(C, format!("no curve preset `{name}`")));
    }
    save_prefs_or_restore(s, |s| &mut s.curve_presets, before)?;
    list(s, None, C)
}

// ---------------------------------------------------------------- reading a preset file

/// Why a preset of a file (or of prefs.json) is left out. A closed list ([`PresetDrop::kind`] is the typed name);
/// the `Display` text is for a message that names the preset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresetDrop {
    NotAnObject,
    EmptyName,
    NameTooLong,
    /// A new line, a tab or another control character in the name (`crop.saveAspect` refuses these too).
    NameHasControlCharacters,
    /// Prefs only: a stored preset with the name of a built-in (an import renames it instead).
    BuiltinName,
    /// Prefs only: the name is already used by an earlier preset.
    DuplicateName,
    /// Every channel is linear: nothing to apply (`curve.savePreset` refuses these too).
    Linear,
    /// A channel (`master`, `red`, ...) with more than [`MAX_POINTS_PER_CURVE`] points.
    TooManyPoints(&'static str),
    /// A field of the wrong type, a point that isn't `[x, y]`.
    Malformed(String),
    /// This many presets past [`MAX_USER_PRESETS`].
    OverCap(usize),
}

impl PresetDrop {
    pub fn kind(&self) -> &'static str {
        match self {
            PresetDrop::NotAnObject => "notAnObject",
            PresetDrop::EmptyName => "emptyName",
            PresetDrop::NameTooLong => "nameTooLong",
            PresetDrop::NameHasControlCharacters => "nameHasControlCharacters",
            PresetDrop::BuiltinName => "builtinName",
            PresetDrop::DuplicateName => "duplicateName",
            PresetDrop::Linear => "linear",
            PresetDrop::TooManyPoints(_) => "tooManyPoints",
            PresetDrop::Malformed(_) => "malformed",
            PresetDrop::OverCap(_) => "overCap",
        }
    }
}

impl std::fmt::Display for PresetDrop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PresetDrop::NotAnObject => f.write_str("not a preset (an object with a name)"),
            PresetDrop::EmptyName => f.write_str("no name"),
            PresetDrop::NameTooLong => write!(f, "name longer than {MAX_PRESET_NAME_CHARS} characters"),
            PresetDrop::NameHasControlCharacters => f.write_str("name can't hold control characters (a new line, a tab)"),
            PresetDrop::BuiltinName => f.write_str("named like a built-in preset"),
            PresetDrop::DuplicateName => f.write_str("name already used by an earlier preset"),
            PresetDrop::Linear => f.write_str("every channel is linear: nothing to apply"),
            PresetDrop::TooManyPoints(ch) => write!(f, "`{ch}` has more than {MAX_POINTS_PER_CURVE} points"),
            PresetDrop::Malformed(m) => f.write_str(m),
            PresetDrop::OverCap(n) => write!(f, "{n} more preset{} than the limit of {MAX_USER_PRESETS}", if *n == 1 { "" } else { "s" }),
        }
    }
}

/// A preset that was left out: its position in the file (or list), its name if it had one, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedPreset {
    pub index: usize,
    pub name: String,
    pub reason: PresetDrop,
}

/// What reading a curve-preset file gave.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedFile {
    /// The presets that read: (position in the file, preset). Names are trimmed, points normalized.
    pub presets: Vec<(usize, CurvePreset)>,
    /// The presets that did not, each with its reason.
    pub dropped: Vec<DroppedPreset>,
    /// What normalizing the points of the kept presets changed (clamped, merged, ...).
    pub adjusted: Normalized,
    /// Keys of a kept preset this version doesn't know (a misspelled channel, a newer field): not imported. A preset
    /// that was left out reports none, and neither does the file's own envelope; `builtin` is known and discarded.
    pub ignored_keys: Vec<String>,
}

/// The keys a preset file may carry: the fields of [`CurvePreset`] as it serializes (so a field added to it is known
/// from the day it exists) and the envelope's `format` / `version`.
fn known_keys() -> &'static [String] {
    static KEYS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        let mut keys: Vec<String> = match serde_json::to_value(CurvePreset { builtin: true, ..Default::default() }) {
            Ok(Value::Object(o)) => o.keys().cloned().collect(),
            // (a struct of numbers and texts always serializes; were it not, every key would be reported as ignored)
            _ => Vec::new(),
        };
        keys.extend(["format", "version"].map(String::from));
        keys
    })
}

/// Why `name` (trimmed) can't name a new or imported preset: the shared name rules ([`name_fault`]) at
/// [`MAX_PRESET_NAME_CHARS`]. The one place the rule lives: `curve.savePreset`, an import and an export all ask it.
fn name_refusal(name: &str) -> Option<PresetDrop> {
    name_fault(name, MAX_PRESET_NAME_CHARS).map(|f| match f {
        NameFault::Empty => PresetDrop::EmptyName,
        NameFault::TooLong => PresetDrop::NameTooLong,
        NameFault::ControlCharacters => PresetDrop::NameHasControlCharacters,
    })
}

/// Why an import would leave out the stored preset `p`: its name (as trimmed), or every channel linear. What an export
/// writes of the user's presets is what this lets through, so a file this app wrote reads back whole. (A list loaded from prefs.json may hold
/// such presets: older versions stored them; see [`sanitize_presets`].)
fn import_refusal(p: &CurvePreset) -> Option<PresetDrop> {
    name_refusal(p.name.trim()).or_else(|| p.is_linear().then_some(PresetDrop::Linear))
}

fn read_points(v: Option<&Value>, key: &'static str) -> std::result::Result<Vec<[f64; 2]>, PresetDrop> {
    let a = match v {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(a)) => a,
        Some(_) => return Err(PresetDrop::Malformed(format!("`{key}` is not a list of [x, y] points"))),
    };
    if a.len() > MAX_POINTS_PER_CURVE {
        return Err(PresetDrop::TooManyPoints(key));
    }
    let mut out = Vec::with_capacity(a.len());
    for (i, p) in a.iter().enumerate() {
        let xy = p.as_array().filter(|x| x.len() == 2).and_then(|x| Some([x.first()?.as_f64()?, x.get(1)?.as_f64()?]));
        match xy {
            Some(xy) => out.push(xy),
            None => return Err(PresetDrop::Malformed(format!("`{key}`: point {i} is not [x, y] with two numbers"))),
        }
    }
    Ok(out)
}

fn normalized_channel(v: Vec<[f64; 2]>, notes: &mut Normalized) -> Vec<[f64; 2]> {
    let (out, n) = normalize_counted(&v);
    notes.add(n);
    out
}

/// One preset of a file: its channels normalized and counted, or why it can't be used (with the name, when it had one).
fn read_preset(v: &Value) -> std::result::Result<(CurvePreset, Normalized, Vec<String>), (String, PresetDrop)> {
    let Some(o) = v.as_object() else { return Err((String::new(), PresetDrop::NotAnObject)) };
    let name = match o.get("name") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(n)) => n.trim().to_string(),
        Some(_) => return Err((String::new(), PresetDrop::Malformed("`name` is not text".into()))),
    };
    if let Some(reason) = name_refusal(&name) {
        return Err((name, reason));
    }
    let channel = |key: &'static str| read_points(o.get(key), key).map_err(|d| (name.clone(), d));
    let (master, red, green, blue) = (channel("master")?, channel("red")?, channel("green")?, channel("blue")?);
    let mut notes = Normalized::default();
    let preset = CurvePreset {
        master: normalized_channel(master, &mut notes),
        red: normalized_channel(red, &mut notes),
        green: normalized_channel(green, &mut notes),
        blue: normalized_channel(blue, &mut notes),
        name: name.clone(),
        builtin: false,
    };
    if preset.is_linear() {
        return Err((name, PresetDrop::Linear));
    }
    let ignored = o.keys().filter(|k| !known_keys().contains(k)).cloned().collect();
    Ok((preset, notes, ignored))
}

/// The `format` and `version` tags `to_file` writes: a file of another format, or of a newer version, is refused
/// by name instead of being read as far as it happens to look like a preset.
fn check_envelope(o: &serde_json::Map<String, Value>) -> std::result::Result<(), String> {
    if let Some(f) = o.get("format")
        && f.as_str() != Some(FILE_FORMAT)
    {
        return Err(format!("not a curve preset file (its format is {f})"));
    }
    match o.get("version") {
        None | Some(Value::Null) => Ok(()),
        Some(v) => match v.as_u64() {
            Some(n) if n <= FILE_VERSION => Ok(()),
            Some(n) => Err(format!("written by a newer version of the app (file version {n}; this one reads up to {FILE_VERSION})")),
            None => Err(format!("the file's `version` is not a whole number ({v})")),
        },
    }
}

/// Presets in a curve-preset file: `{format, version, presets: [...]}`, a bare array, or one preset. Each preset is
/// read on its own: one that can't be used is listed in `dropped` and the others still come through, up to
/// [`MAX_USER_PRESETS`] kept (what follows is one `OverCap` entry, not read). An error when the file is no
/// curve-preset file, or none of its presets can be used.
pub fn parse_file(bytes: &[u8]) -> std::result::Result<ParsedFile, String> {
    let v: Value = serde_json::from_slice(bytes).map_err(|e| format!("not a curve preset file: {e}"))?;
    let items: &[Value] = match &v {
        Value::Object(o) => {
            check_envelope(o)?;
            match o.get("presets") {
                Some(Value::Array(a)) => a,
                Some(_) => return Err("not a curve preset file: `presets` is not a list".into()),
                None => std::slice::from_ref(&v),
            }
        }
        Value::Array(a) => a,
        _ => return Err("not a curve preset file".into()),
    };
    if items.is_empty() {
        return Err("no curve presets in the file".into());
    }
    let mut out = ParsedFile::default();
    for (index, item) in items.iter().enumerate() {
        // the cap counts the presets kept, not the positions passed: unusable ones early in the file don't use it up
        if out.presets.len() >= MAX_USER_PRESETS {
            out.dropped.push(DroppedPreset { index, name: String::new(), reason: PresetDrop::OverCap(items.len() - index) });
            break;
        }
        match read_preset(item) {
            Ok((preset, notes, ignored)) => {
                out.adjusted.add(notes);
                for k in ignored {
                    if !out.ignored_keys.contains(&k) {
                        out.ignored_keys.push(k);
                    }
                }
                out.presets.push((index, preset));
            }
            Err((name, reason)) => out.dropped.push(DroppedPreset { index, name, reason }),
        }
    }
    if out.presets.is_empty() {
        let first = out.dropped.first().map(|d| format!(": {}", d.reason)).unwrap_or_default();
        return Err(format!("no curve preset in the file could be used ({} left out{first})", out.dropped.len()));
    }
    Ok(out)
}

/// What [`sanitize_presets`] made of a stored list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sanitized {
    pub presets: Vec<CurvePreset>,
    pub dropped: Vec<DroppedPreset>,
    /// Presets that were kept but changed: name trimmed, points normalized, a hand-set `builtin` flag cleared.
    pub adjusted: usize,
}

/// The user presets of a library's prefs.json as the commands could have made them: names trimmed and not empty,
/// not a built-in's, unique ([`same_name`], the first stays); points normalized and at most
/// [`MAX_POINTS_PER_CURVE`] a channel; `builtin` false (never stored); at most [`MAX_USER_PRESETS`]. A hand-edited
/// file can't put in what the commands refuse; what is left out is returned with the reason, so the caller can warn
/// (the next save writes the list without it). Long names, names with control characters and linear presets are kept:
/// older versions stored them (an import refuses them, and an export leaves them out: [`import_refusal`]).
pub fn sanitize_presets(list: Vec<CurvePreset>) -> Sanitized {
    let mut out = Sanitized::default();
    let mut seen: HashSet<String> = HashSet::new();
    let total = list.len();
    for (index, mut p) in list.into_iter().enumerate() {
        let name = p.name.trim().to_string();
        let too_many = [("master", &p.master), ("red", &p.red), ("green", &p.green), ("blue", &p.blue)]
            .into_iter()
            .find(|(_, v)| v.len() > MAX_POINTS_PER_CURVE)
            .map(|(k, _)| k);
        let reason = if name.is_empty() {
            Some(PresetDrop::EmptyName)
        } else if is_builtin_name(&name) {
            Some(PresetDrop::BuiltinName)
        } else if seen.contains(&name_key(&name)) {
            Some(PresetDrop::DuplicateName)
        } else {
            too_many.map(PresetDrop::TooManyPoints)
        };
        if let Some(reason) = reason {
            out.dropped.push(DroppedPreset { index, name, reason });
            continue;
        }
        if out.presets.len() >= MAX_USER_PRESETS {
            out.dropped.push(DroppedPreset { index, name, reason: PresetDrop::OverCap(total - index) });
            break;
        }
        let (master, red, green, blue) = (normalize(&p.master), normalize(&p.red), normalize(&p.green), normalize(&p.blue));
        if p.name != name || p.builtin || (&master, &red, &green, &blue) != (&p.master, &p.red, &p.green, &p.blue) {
            out.adjusted += 1;
        }
        (p.name, p.builtin, p.master, p.red, p.green, p.blue) = (name.clone(), false, master, red, green, blue);
        seen.insert(name_key(&name));
        out.presets.push(p);
    }
    out
}

/// The JSON of a curve-preset file holding `presets` (points normalized, never the `builtin` flag). An error rather
/// than an empty string when it can't be written: an export must not write an empty file and call it a success.
pub fn to_file(presets: &[CurvePreset]) -> std::result::Result<String, String> {
    let presets: Vec<CurvePreset> = presets
        .iter()
        .map(|p| CurvePreset {
            name: p.name.clone(),
            master: normalize(&p.master),
            red: normalize(&p.red),
            green: normalize(&p.green),
            blue: normalize(&p.blue),
            builtin: false,
        })
        .collect();
    serde_json::to_string_pretty(&json!({"format": FILE_FORMAT, "version": FILE_VERSION, "presets": presets}))
        .map_err(|e| format!("can't write the curve presets: {e}"))
}

fn import_presets(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "curve.importPresets";
    let paths = paths_param(p, C)?;
    let before = s.curve_presets.clone();
    let (mut imported, mut failed): (Vec<String>, Vec<(String, String)>) = Default::default();
    let mut dropped: Vec<(String, DroppedPreset)> = Vec::new();
    let mut adjusted = Normalized::default();
    let mut ignored_keys: Vec<(String, String)> = Vec::new();
    // names ([`name_key`]) this call stored (a name twice in the files is one stored preset, the later wins), and the
    // ones of them that replaced a preset the library held before the call
    let mut stored: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut was_replaced: HashSet<String> = HashSet::new();
    for f in &paths {
        let file = match read_file_capped(f, MAX_FILE_BYTES, "curve preset").and_then(|b| parse_file(&b)) {
            Ok(file) => file,
            Err(e) => {
                failed.push((f.clone(), e));
                continue;
            }
        };
        adjusted.add(file.adjusted);
        ignored_keys.extend(file.ignored_keys.into_iter().map(|k| (f.clone(), k)));
        dropped.extend(file.dropped.into_iter().map(|d| (f.clone(), d)));
        for (index, mut preset) in file.presets {
            if is_builtin_name(&preset.name) {
                preset.name = format!("{} (imported)", preset.name);
            }
            let (name, key) = (preset.name.clone(), name_key(&preset.name));
            let stored_by_this_call = stored.contains_key(&key);
            match upsert(s, preset) {
                Ok(replaced) => {
                    if replaced && !stored_by_this_call {
                        was_replaced.insert(key.clone());
                    }
                }
                Err(ListFull) => {
                    dropped.push((f.clone(), DroppedPreset { index, name, reason: PresetDrop::OverCap(1) }));
                    continue;
                }
            }
            match stored.get(&key) {
                // the same name again: one stored preset, under the later spelling
                Some(&i) => {
                    if let Some(x) = imported.get_mut(i) {
                        *x = name;
                    }
                }
                None => {
                    stored.insert(key, imported.len());
                    imported.push(name);
                }
            }
        }
    }
    // by the last spelling, once each, in the order they were first stored
    let replaced: Vec<&String> = imported.iter().filter(|n| was_replaced.contains(&name_key(n))).collect();
    if imported.is_empty() && !failed.is_empty() && failed.len() == paths.len() {
        let why: Vec<String> = failed.iter().map(|(f, e)| format!("{f}: {e}")).collect();
        return Err(bad(C, format!("no presets imported ({})", why.join("; "))));
    }
    if !imported.is_empty() {
        save_prefs_or_restore(s, |s| &mut s.curve_presets, before)?;
    }
    Ok(json!({
        "imported": imported,
        "replaced": replaced,
        "failed": failed.iter().map(|(f, e)| json!([f, e])).collect::<Vec<_>>(),
        "dropped": dropped.iter().map(|(f, d)| json!({"file": f, "index": d.index, "name": d.name, "kind": d.reason.kind(), "reason": d.reason.to_string()})).collect::<Vec<_>>(),
        "adjusted": {"pointsClamped": adjusted.clamped, "pointsMerged": adjusted.merged, "pointsNonFinite": adjusted.non_finite, "curvesCleared": adjusted.cleared},
        "ignoredKeys": ignored_keys.iter().map(|(f, k)| json!([f, k])).collect::<Vec<_>>(),
    }))
}

fn export_presets(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "curve.exportPresets";
    let path = str_param(p, "path").filter(|x| !x.trim().is_empty()).ok_or_else(|| bad(C, "missing `path`"))?;
    let mut path = std::path::PathBuf::from(path);
    if path.extension().is_none() {
        path.set_extension(CURVE_PRESET_EXT);
    }
    let names = str_list_opt(p, "names", C)?;
    // (the names asked for that no preset has, so a typo is told and not silently left out)
    let (candidates, unmatched): (Vec<CurvePreset>, Vec<String>) = match &names {
        Some(n) => {
            let all = all_presets(s);
            let unmatched = n.iter().filter(|m| !all.iter().any(|x| same_name(&x.name, m.trim()))).cloned().collect();
            (all.into_iter().filter(|x| n.iter().any(|m| same_name(&x.name, m.trim()))).collect(), unmatched)
        }
        None => (s.curve_presets.clone(), Vec::new()),
    };
    if candidates.is_empty() {
        return Err(bad(C, "no curve presets to export (save one first, or pass names)"));
    }
    // a preset the importer would refuse is left out and reported: the file reads back whole
    let (mut chosen, mut skipped): (Vec<CurvePreset>, Vec<(String, PresetDrop)>) = (Vec::new(), Vec::new());
    for c in candidates {
        // (a built-in is exported when asked for by name, whatever it holds: it comes back under "<name> (imported)")
        match import_refusal(&c).filter(|_| !c.builtin) {
            None => chosen.push(c),
            Some(why) => skipped.push((c.name, why)),
        }
    }
    if chosen.is_empty() {
        let why: Vec<String> = skipped.iter().map(|(n, w)| format!("`{n}`: {w}")).collect();
        return Err(bad(C, format!("none of the presets can be exported ({})", why.join("; "))));
    }
    let target = path.to_string_lossy();
    s.check_write_target(&target).map_err(|e| bad(C, e))?;
    let json = to_file(&chosen).map_err(|e| bad(C, e))?;
    crate::export::write_file_durable(&target, json.as_bytes()).map_err(crate::EngineError::Other)?;
    Ok(json!({
        "path": path.display().to_string(),
        "count": chosen.len(),
        "unmatched": unmatched,
        "skipped": skipped.iter().map(|(n, w)| json!({"name": n, "kind": w.kind(), "reason": w.to_string()})).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests;
