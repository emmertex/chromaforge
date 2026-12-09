//! The crop tool's aspect-ratio list (issue #1854): the built-in ratios, which of them the user
//! hid, and the ratios the user saved under a name (as many as they like, in their own order),
//! kept with the library preferences. Picking one is `crop.aspect` with its value.
//!
//! Names are compared with a Unicode lower-casing ([`name_key`]: `É` is `é`), keys of the built-in
//! ratios exactly: a key is the value `crop.aspect` takes, which only knows the lower-case `4x5`.
//! What a hand-edited or newer prefs.json holds that this build can't keep is not lost without a word:
//! [`CropAspects::sanitize`] hands back every entry it leaves out, with the reason.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, index_req, str_param};
use crate::{Result, Session};

/// The built-in ratios of the aspect menu, in menu order: (label, `crop.aspect` value).
pub const BUILTIN_ASPECTS: [(&str, &str); 10] = [
    ("Free", "free"),
    ("Original", "original"),
    ("1 × 1", "1x1"),
    ("4 × 5 / 8 × 10", "4x5"),
    ("8.5 × 11", "8.5x11"),
    ("5 × 7", "5x7"),
    ("2 × 3 / 4 × 6", "2x3"),
    ("4 × 3", "4x3"),
    ("16 × 9", "16x9"),
    ("16 × 10", "16x10"),
];

/// The built-in keys the menu always shows (never hidden).
pub const ALWAYS_SHOWN: [&str; 2] = ["free", "original"];

/// The longest name a saved ratio may have, in characters.
pub const MAX_NAME_CHARS: usize = 64;

/// The most ratios a user may save (the same cap as naming presets).
pub const MAX_CUSTOM_ASPECTS: usize = 500;

/// A ratio the user saved under a name (`[width, height]`): it passes [`valid_ratio`], as `crop.saveAspect` and
/// [`CropAspects::sanitize`] check (finite, positive, 1:20 to 20:1, neither side rounding to zero hundredths).
/// `crop.saveAspect` stores the pair as `crop.aspect` applies it (rounded to hundredths: `4.004:5` is `4:5`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomAspect {
    pub name: String,
    pub aspect: [f64; 2],
}

/// Why an entry of prefs.json is not in the aspect menu. A closed list: callers branch on it, [`DropReason::describe`]
/// is for a log line or a warning that names the entry (not a localized UI string).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropReason {
    /// `cropAspects` itself is not an object.
    NotAnObject,
    /// `custom` / `hidden` is not a list (the whole value is dropped).
    NotAList,
    /// An entry that is not a `{name, aspect: [w, h]}` / a text.
    NotReadable,
    EmptyName,
    NameTooLong,
    NameHasControlCharacters,
    /// The name of a built-in ratio (its label or key).
    BuiltinName,
    /// A ratio `crop.aspect` would refuse.
    InvalidRatio,
    /// A name already taken (ignoring case); the first one stays.
    DuplicateName,
    /// Past [`MAX_CUSTOM_ASPECTS`].
    TooMany,
    /// A key that is no built-in ratio, or Free / Original.
    NotHideable,
    DuplicateKey,
}

impl DropReason {
    pub fn describe(self) -> &'static str {
        match self {
            DropReason::NotAnObject => "not an object",
            DropReason::NotAList => "not a list",
            DropReason::NotReadable => "not a readable entry",
            DropReason::EmptyName => "empty name",
            DropReason::NameTooLong => "name too long",
            DropReason::NameHasControlCharacters => "name with control characters",
            DropReason::BuiltinName => "name of a built-in ratio",
            DropReason::InvalidRatio => "ratio crop.aspect would refuse",
            DropReason::DuplicateName => "name already used",
            DropReason::TooMany => "more saved ratios than allowed",
            DropReason::NotHideable => "not a built-in ratio that can be hidden",
            DropReason::DuplicateKey => "listed twice",
        }
    }
}

/// An entry of prefs.json's `cropAspects` that is not kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedAspect {
    /// `cropAspects`, `custom` or `hidden`.
    pub list: &'static str,
    /// The entry's name or key, or its JSON abbreviated to 80 characters.
    pub what: String,
    pub reason: DropReason,
}

/// The user's part of the aspect menu: saved ratios in menu order, hidden built-in keys.
///
/// Read leniently ([`CropAspects::from_value`]): an entry that doesn't read, a list that isn't one, even a
/// `cropAspects` that isn't an object never fails the whole prefs.json (which holds every other preference too);
/// each is set aside in `unread` for [`CropAspects::sanitize`] to report.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct CropAspects {
    pub custom: Vec<CustomAspect>,
    pub hidden: Vec<String>,
    /// What prefs.json held that didn't read (never written back; see [`CropAspects::sanitize`]).
    #[serde(skip)]
    pub unread: Vec<DroppedAspect>,
}

fn brief(v: &Value) -> String {
    v.to_string().chars().take(80).collect()
}

impl<'de> Deserialize<'de> for CropAspects {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        Ok(CropAspects::from_value(&<Value as Deserialize>::deserialize(d)?))
    }
}

impl CropAspects {
    /// Read `cropAspects` as prefs.json holds it: every entry that reads is kept, the others (and a value of the
    /// wrong type) are listed in `unread`. Absent / null is an empty menu.
    pub fn from_value(v: &Value) -> CropAspects {
        let mut out = CropAspects::default();
        let o = match v {
            Value::Null => return out,
            Value::Object(o) => o,
            other => {
                out.unread.push(DroppedAspect { list: "cropAspects", what: brief(other), reason: DropReason::NotAnObject });
                return out;
            }
        };
        match o.get("custom") {
            None | Some(Value::Null) => {}
            Some(Value::Array(items)) => {
                for i in items {
                    match serde_json::from_value::<CustomAspect>(i.clone()) {
                        Ok(a) => out.custom.push(a),
                        Err(_) => out.unread.push(DroppedAspect { list: "custom", what: brief(i), reason: DropReason::NotReadable }),
                    }
                }
            }
            Some(other) => out.unread.push(DroppedAspect { list: "custom", what: brief(other), reason: DropReason::NotAList }),
        }
        match o.get("hidden") {
            None | Some(Value::Null) => {}
            Some(Value::Array(items)) => {
                for i in items {
                    match i.as_str() {
                        Some(k) => out.hidden.push(k.to_string()),
                        None => out.unread.push(DroppedAspect { list: "hidden", what: brief(i), reason: DropReason::NotReadable }),
                    }
                }
            }
            Some(other) => out.unread.push(DroppedAspect { list: "hidden", what: brief(other), reason: DropReason::NotAList }),
        }
        out
    }

    /// Only what the commands would have accepted: a hand-edited prefs.json can't add a ratio
    /// `crop.aspect` refuses, an empty, built-in or duplicate name, or hide Free / Original. Returns what was
    /// left out, with the reasons (those that didn't read included): the next save of prefs.json writes the list
    /// without them, so the caller should say so (a library warning) instead of letting them go silently.
    pub fn sanitize(mut self) -> (CropAspects, Vec<DroppedAspect>) {
        let mut dropped = std::mem::take(&mut self.unread);
        let mut custom: Vec<CustomAspect> = Vec::new();
        for a in self.custom {
            let name = a.name.trim();
            let key = name_key(name);
            let reason = if let Err(r) = check_name(name) {
                Some(r)
            } else if !valid_ratio(a.aspect[0], a.aspect[1]) {
                Some(DropReason::InvalidRatio)
            } else if custom.iter().any(|c| name_key(&c.name) == key) {
                Some(DropReason::DuplicateName)
            } else if custom.len() >= MAX_CUSTOM_ASPECTS {
                Some(DropReason::TooMany)
            } else {
                None
            };
            match reason {
                None => custom.push(CustomAspect { name: name.to_string(), aspect: a.aspect }),
                Some(reason) => dropped.push(DroppedAspect { list: "custom", what: a.name, reason }),
            }
        }
        let mut hidden: Vec<String> = Vec::new();
        for key in self.hidden {
            if !hideable(&key) {
                dropped.push(DroppedAspect { list: "hidden", what: key, reason: DropReason::NotHideable });
            } else if hidden.contains(&key) {
                dropped.push(DroppedAspect { list: "hidden", what: key, reason: DropReason::DuplicateKey });
            } else {
                hidden.push(key);
            }
        }
        (CropAspects { custom, hidden, unread: Vec::new() }, dropped)
    }

    /// [`CropAspects::sanitize`] without the report.
    pub fn sanitized(self) -> CropAspects {
        self.sanitize().0
    }

    pub fn is_hidden(&self, key: &str) -> bool {
        self.hidden.iter().any(|k| k == key)
    }
}

/// A ratio `crop.aspect` takes as `[w, h]`: both positive and finite, at most 20:1 either way,
/// and each at least 0.005 so it doesn't round to zero hundredths (what `crop.aspect` stores).
/// The same check `crop.aspect` makes, so a ratio saved in the menu can always be applied.
pub fn valid_ratio(w: f64, h: f64) -> bool {
    check_ratio("crop.aspect", w, h).is_ok()
}

/// `[w, h]` as `crop.aspect` stores it (rounded to hundredths), or the error `crop.aspect` gives for `command`.
pub fn check_ratio(command: &str, w: f64, h: f64) -> Result<[f64; 2]> {
    let (a, b) = super::develop::aspect_tuple(command, w, h)?;
    Ok([f64::from(a) / 100.0, f64::from(b) / 100.0])
}

/// A built-in ratio the menu may leave out (every one but Free and Original). Keys are exact: they are the values
/// `crop.aspect` takes.
fn hideable(key: &str) -> bool {
    !ALWAYS_SHOWN.contains(&key) && BUILTIN_ASPECTS.iter().any(|(_, k)| *k == key)
}

/// `name` as names are compared: lower-cased by Unicode rules (`É` and `é` are one name). The standard library has
/// no full case folding (`ß` stays distinct from `ss`).
fn name_key(name: &str) -> String {
    name.chars().flat_map(char::to_lowercase).collect()
}

fn is_builtin_name(name: &str) -> bool {
    let key = name_key(name);
    BUILTIN_ASPECTS.iter().any(|(label, k)| name_key(label) == key || name_key(k) == key)
}

fn check_name(name: &str) -> std::result::Result<(), DropReason> {
    if name.is_empty() {
        Err(DropReason::EmptyName)
    } else if name.chars().count() > MAX_NAME_CHARS {
        Err(DropReason::NameTooLong)
    } else if name.chars().any(char::is_control) {
        Err(DropReason::NameHasControlCharacters)
    } else if is_builtin_name(name) {
        Err(DropReason::BuiltinName)
    } else {
        Ok(())
    }
}

fn name_message(reason: DropReason, name: &str) -> String {
    match reason {
        DropReason::EmptyName => "missing `name`".into(),
        DropReason::NameTooLong => format!("the name is longer than {MAX_NAME_CHARS} characters"),
        DropReason::NameHasControlCharacters => "the name can't hold control characters (a new line, a tab)".into(),
        DropReason::BuiltinName => format!("`{name}` is a built-in ratio: choose another name"),
        other => other.describe().into(),
    }
}

fn name_param(p: &Value, c: &str) -> Result<String> {
    str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()).map(str::to_string).ok_or_else(|| bad(c, "missing `name`"))
}

/// `[w, h]` or `"WxH"` (`x`, `X` or `:`), as `crop.aspect` applies it: rounded to hundredths.
fn ratio_param(p: &Value, c: &str) -> Result<[f64; 2]> {
    let (w, h) = match p.get("aspect") {
        Some(Value::Array(a)) if a.len() == 2 => match (a.first().and_then(Value::as_f64), a.get(1).and_then(Value::as_f64)) {
            (Some(w), Some(h)) => (w, h),
            _ => return Err(bad(c, "use [w, h] with two numbers")),
        },
        Some(Value::String(s)) => {
            let (w, h) = s.split_once(['x', 'X', ':']).ok_or_else(|| bad(c, "use [w, h] or \"WxH\""))?;
            match (w.trim().parse::<f64>(), h.trim().parse::<f64>()) {
                (Ok(w), Ok(h)) => (w, h),
                _ => return Err(bad(c, "use [w, h] or \"WxH\"")),
            }
        }
        Some(_) => return Err(bad(c, "use [w, h] or \"WxH\"")),
        None => return Err(bad(c, "missing `aspect`")),
    };
    check_ratio(c, w, h)
}

fn position(s: &Session, name: &str) -> Option<usize> {
    let key = name_key(name);
    s.crop_aspects.custom.iter().position(|a| name_key(&a.name) == key)
}

/// Built-ins first (each with `hidden`), then the saved ones, in menu order.
fn list(s: &Session) -> Value {
    let mut v: Vec<Value> = BUILTIN_ASPECTS
        .iter()
        .map(|(label, key)| json!({"name": label, "aspect": key, "builtin": true, "hidden": s.crop_aspects.is_hidden(key)}))
        .collect();
    v.extend(s.crop_aspects.custom.iter().map(|a| json!({"name": a.name, "aspect": a.aspect, "builtin": false, "hidden": false})));
    json!({"aspects": v})
}

/// Write prefs.json after `field` of the session was changed, or put `before` back when the write fails: the
/// menus never show what prefs.json doesn't hold. One mechanism for every user list kept in prefs.json (saved ratios,
/// point-curve presets), so they fail the same way.
pub(crate) fn save_prefs_or_restore<T>(s: &mut Session, field: fn(&mut Session) -> &mut T, before: T) -> Result<()> {
    if let Err(e) = s.save_prefs() {
        *field(s) = before;
        return Err(e);
    }
    Ok(())
}

/// Write prefs.json after a change to the saved ratios, and the new list. When the write fails the
/// change is undone (`before`).
fn persist(s: &mut Session, before: CropAspects) -> Result<Value> {
    save_prefs_or_restore(s, |s| &mut s.crop_aspects, before)?;
    Ok(list(s))
}

fn save(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "crop.saveAspect";
    let before = s.crop_aspects.clone();
    let name = name_param(p, C)?;
    check_name(&name).map_err(|r| bad(C, name_message(r, &name)))?;
    let aspect = ratio_param(p, C)?;
    let entry = CustomAspect { name, aspect };
    match position(s, &entry.name) {
        Some(i) => {
            if let Some(a) = s.crop_aspects.custom.get_mut(i) {
                *a = entry;
            }
        }
        None if s.crop_aspects.custom.len() >= MAX_CUSTOM_ASPECTS => {
            return Err(bad(C, format!("at most {MAX_CUSTOM_ASPECTS} ratios can be saved: delete one first")));
        }
        None => s.crop_aspects.custom.push(entry),
    }
    persist(s, before)
}

fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "crop.deleteAspect";
    let before = s.crop_aspects.clone();
    let name = name_param(p, C)?;
    if is_builtin_name(&name) {
        return Err(bad(C, "built-in ratios can't be deleted (crop.hideAspect hides them)"));
    }
    let i = position(s, &name).ok_or_else(|| bad(C, format!("no saved ratio `{name}`")))?;
    s.crop_aspects.custom.remove(i);
    persist(s, before)
}

/// `crop.moveAspect`: `to` is the position the ratio ends up at (0 = first, the number of saved ratios minus one =
/// last); beyond that is an error, not a silent move to the end. Moving a ratio where it is writes nothing.
fn move_to(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "crop.moveAspect";
    let before = s.crop_aspects.clone();
    let name = name_param(p, C)?;
    let to = index_req(p, "to", C)?;
    let from = position(s, &name).ok_or_else(|| bad(C, format!("no saved ratio `{name}`")))?;
    let last = s.crop_aspects.custom.len().saturating_sub(1);
    if to > last {
        return Err(bad(C, format!("`to` is {to}, but the last position is {last} ({} saved ratios)", last + 1)));
    }
    if to == from {
        return Ok(list(s));
    }
    let a = s.crop_aspects.custom.remove(from);
    s.crop_aspects.custom.insert(to, a);
    persist(s, before)
}

fn hide(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "crop.hideAspect";
    let before = s.crop_aspects.clone();
    let key = str_param(p, "aspect").ok_or_else(|| bad(C, "missing `aspect` (a built-in ratio's key, like \"4x5\")"))?;
    if !hideable(key) {
        return Err(bad(C, format!("`{key}` is not a built-in ratio that can be hidden (Free and Original always show)")));
    }
    let hidden = match p.get("hidden") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(other) => return Err(bad(C, format!("`hidden` must be true or false, not {other}"))),
    };
    s.crop_aspects.hidden.retain(|k| k != key);
    if hidden {
        s.crop_aspects.hidden.push(key.to_string());
    }
    persist(s, before)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            query "crop.aspects",
            "Crop Aspect Ratios",
            [],
            None,
            "{} → {aspects: [{name, aspect: built-in key (\"4x5\") or [w, h], builtin, hidden}]}: the aspect menu, built-ins first, then the saved ratios in order",
            always,
            |s, _| Ok(list(s))
        ),
        cmd!(
            "crop.saveAspect",
            "Save Crop Aspect Ratio",
            [],
            None,
            "{name, aspect: [w, h] | \"WxH\"}: adds a ratio to the aspect menu under a name (any number of them; the same name replaces it in place), saved with the library",
            always,
            save
        ),
        cmd!("crop.deleteAspect", "Delete Crop Aspect Ratio", [], None, "{name}: removes a saved ratio from the aspect menu", always, delete),
        cmd!(
            "crop.moveAspect",
            "Move Crop Aspect Ratio",
            [],
            None,
            "{name, to}: moves a saved ratio to position `to` (0 = first, the last saved one is the highest; beyond it is an error) among the saved ones",
            always,
            move_to
        ),
        cmd!(
            "crop.hideAspect",
            "Hide Crop Aspect Ratio",
            [],
            None,
            "{aspect: built-in key (\"4x5\"), hidden?: bool (default true)}: leaves a built-in ratio out of the aspect menu, or shows it again (Free and Original always show)",
            always,
            hide
        ),
    ]
}
