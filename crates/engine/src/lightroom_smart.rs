//! Lightroom Classic smart-collection rules → smart-album rules, where they can be expressed.
//!
//! A smart collection's rules are a Lua table in `AgLibraryCollectionContent.content`
//! (`owningModule = "ag.library.smart_collection"`): positional criteria tables
//! `{ criteria = "rating", operation = ">=", value = 3 }` (or nested groups with their own
//! `combine`) and a `combine` of `"intersect"` (all), `"union"` (any) or `"exclude"` (none).
//! Anything we can't express exactly returns `Err` with the reason; the caller then keeps the
//! collection's current membership as a regular album and archives the original rules.
//!
//! Sources: own design, from the structure of the Lua literal as described in public prose
//! write-ups of the catalog format; no Adobe code or data.

use lcc_catalog::{AlbumId, Match, Rule, RuleSet};
use serde_json::{Value, json};

use crate::preset_import::{Lua, parse_lua};

const MAX_DEPTH: usize = 16;

/// The most conditions one smart collection's rules may come to, counting each collection a `collection` criterion
/// matches and each word a criterion is split into. Far past a real collection; it bounds what a crafted catalog's
/// criteria times matching collections costs in memory and in the saved library. A collection past it is not
/// shortened: it stays static, with the reason.
pub(crate) const MAX_CONDITIONS: usize = 5_000;

fn too_many() -> String {
    format!("its rules come to more than {MAX_CONDITIONS} conditions")
}

/// How many conditions `rule` is.
pub(crate) fn conditions(rule: &Rule) -> usize {
    match rule {
        Rule::Group { group } => group.rules.iter().map(conditions).fold(0, usize::saturating_add),
        _ => 1,
    }
}

/// The rule set a smart collection's `content` describes, or why it can't be expressed.
/// `collections` are the imported ordinary collections (not sets, not smart collections), name and
/// album, which a `collection` rule (a text match on the names of the collections a photo is in)
/// resolves against.
pub(crate) fn smart_rules(content: &str, collections: &[(&str, AlbumId)]) -> Result<RuleSet, String> {
    let root = parse_lua(content)?;
    let mut room = MAX_CONDITIONS;
    group(&root, 0, collections, &mut room)
}

/// `room`: the conditions the collection's rules may still take.
fn group(t: &Lua, depth: usize, collections: &[(&str, AlbumId)], room: &mut usize) -> Result<RuleSet, String> {
    if depth > MAX_DEPTH {
        return Err("smart rules nest too deeply".into());
    }
    let Lua::Table(items, _) = t else { return Err("smart rules are not a table".into()) };
    let mode = match t.get("combine").and_then(Lua::str).unwrap_or("intersect") {
        "intersect" => Match::All,
        "union" => Match::Any,
        "exclude" => Match::None,
        other => return Err(format!("unknown combine `{other}`")),
    };
    let mut rules = Vec::new();
    for item in items {
        if item.get("criteria").is_some() {
            let rule = criterion(item, collections, *room)?;
            *room = room.checked_sub(conditions(&rule)).ok_or_else(too_many)?;
            rules.push(rule);
        } else {
            rules.push(Rule::Group { group: group(item, depth + 1, collections, room)? });
        }
    }
    if rules.is_empty() {
        return Err("smart collection has no rules".into());
    }
    Ok(RuleSet { mode, rules })
}

fn num(v: Option<&Lua>) -> Option<f64> {
    match v {
        Some(Lua::Num(n)) if n.is_finite() => Some(*n),
        Some(Lua::Str(s)) => s.trim().parse().ok().filter(|n: &f64| n.is_finite()),
        _ => None,
    }
}

fn field(field: &str, op: &str, value: Value) -> Rule {
    Rule::Field { field: field.into(), op: op.into(), value }
}

fn number_op(op: &str) -> Option<&'static str> {
    Some(match op {
        "==" => "is",
        "!=" => "isNot",
        ">=" => "gte",
        "<=" => "lte",
        ">" => "gt",
        "<" => "lt",
        _ => return None,
    })
}

/// A Lightroom date value (`2024-05-01`, optionally with a time) as a rule date, or `None`.
fn date(v: Option<&Lua>) -> Option<String> {
    let s = v.and_then(Lua::str)?.trim();
    let day = s.get(..10).unwrap_or(s);
    let ok = day.len() == 10 && day.char_indices().all(|(i, c)| if i == 4 || i == 7 { c == '-' } else { c.is_ascii_digit() });
    ok.then(|| day.to_string())
}

/// Whether a collection name matches Lightroom's text operation on collection names.
fn name_matches(name: &str, op: &str, value: &str) -> Option<bool> {
    let name = name.to_lowercase();
    let value = value.to_lowercase();
    let mut words = value.split_whitespace();
    Some(match op {
        "all" | "words" => words.all(|w| name.contains(w)),
        "any" => words.any(|w| name.contains(w)),
        "beginsWith" => name.starts_with(value.trim()),
        "endsWith" => name.ends_with(value.trim()),
        "==" => name == value.trim(),
        _ => return None,
    })
}

/// Lightroom keeps apertures as APEX values (`f = 2^(av / 2)`), native rules compare the f-number.
/// The catalog's APEX values are rounded, so each bound is widened by 1% (an exact `==` / `!=`
/// can't be expressed and stays static).
fn aperture(op: &str, av: f64, av2: Option<f64>) -> Option<Rule> {
    const TOL: f64 = 0.01;
    let f = |a: f64| (a / 2.0).exp2();
    let (lo, hi) = (f(av), av2.map(f));
    if !lo.is_finite() || hi.is_some_and(|h| !h.is_finite()) {
        return None;
    }
    Some(match op {
        "==" => field("aperture", "between", json!([lo * (1.0 - TOL), lo * (1.0 + TOL)])),
        ">=" => field("aperture", "gte", json!(lo * (1.0 - TOL))),
        ">" => field("aperture", "gt", json!(lo * (1.0 + TOL))),
        "<=" => field("aperture", "lte", json!(lo * (1.0 + TOL))),
        "<" => field("aperture", "lt", json!(lo * (1.0 - TOL))),
        "in" => field("aperture", "between", json!([lo * (1.0 - TOL), hi? * (1.0 + TOL)])),
        _ => return None,
    })
}

/// Lightroom's stored shutter speed is log2 of 1/seconds (1/100 s is 6.643856), so a larger stored
/// value is a faster shutter and every comparison flips. The stored numbers are rounded, so each
/// bound is widened by a hundredth of a stop (an exact `==` / `!=` becomes a band).
fn shutter(op: &str, ev: f64, ev2: Option<f64>) -> Option<Rule> {
    const TOL: f64 = 0.01;
    let secs = |e: f64| (-e).exp2();
    if !ev.is_finite() || ev2.is_some_and(|e| !e.is_finite()) {
        return None;
    }
    let band = |e: f64| field("shutterSpeed", "between", json!([secs(e + TOL), secs(e - TOL)]));
    Some(match op {
        "==" => band(ev),
        "!=" => Rule::Group { group: RuleSet { mode: Match::None, rules: vec![band(ev)] } },
        ">=" => field("shutterSpeed", "lte", json!(secs(ev - TOL))),
        ">" => field("shutterSpeed", "lt", json!(secs(ev + TOL))),
        "<=" => field("shutterSpeed", "gte", json!(secs(ev + TOL))),
        "<" => field("shutterSpeed", "gt", json!(secs(ev - TOL))),
        "in" => {
            let (a, b) = (ev, ev2?);
            field("shutterSpeed", "between", json!([secs(a.max(b) + TOL), secs(a.min(b) - TOL)]))
        }
        _ => return None,
    })
}

/// A yes/no criterion: `isTrue` / `isFalse` (stored with `value = true`), or `==` / `!=` on a
/// boolean value. `None` when the value is missing or not a boolean (Flash's "Unknown").
fn yes_no(op: &str, value: Option<&Lua>) -> Option<bool> {
    let given = match value {
        Some(Lua::Bool(b)) => Some(*b),
        Some(Lua::Num(n)) if *n == 0.0 || *n == 1.0 => Some(*n == 1.0),
        _ => None,
    };
    match op {
        "isTrue" => Some(true),
        "isFalse" => Some(false),
        "==" => given,
        "!=" => given.map(|b| !b),
        _ => None,
    }
}

/// A choice criterion (`==` is, `!=` is not) on one of Cf's choice ids.
fn choice(target: &str, op: &str, id: &str) -> Option<Rule> {
    match op {
        "==" => Some(field(target, "is", json!(id))),
        "!=" => Some(field(target, "isNot", json!(id))),
        _ => None,
    }
}

fn number_rule(target: &str, op: &str, c: &Lua) -> Option<Rule> {
    let n = num(c.get("value"))?;
    if op == "in" {
        return Some(field(target, "between", json!([n, num(c.get("value2"))?])));
    }
    Some(field(target, number_op(op)?, json!(n)))
}

fn criterion(c: &Lua, collections: &[(&str, AlbumId)], room: usize) -> Result<Rule, String> {
    let name = c.get("criteria").and_then(Lua::str).unwrap_or_default();
    let op = c.get("operation").and_then(Lua::str).unwrap_or_default();
    let value = c.get("value");
    let unsupported = || format!("rule `{name} {op}` has no equivalent");
    // each word of these is a condition of its own: counted before any is built
    let splits = matches!(op, "all" | "any" | "noneOf") || (name == "folder" && op == "words");
    if splits && name != "collection" && value.and_then(Lua::str).is_some_and(|v| v.split_whitespace().nth(room).is_some()) {
        return Err(too_many());
    }
    match name {
        "collection" => {
            // Resolved now against the collections imported with it: a collection made later
            // isn't matched by name (the archive keeps the original rule).
            let text = value.and_then(Lua::str).unwrap_or_default();
            if text.trim().is_empty() {
                return Err(unsupported());
            }
            let mut rules = Vec::new();
            for (n, id) in collections {
                if name_matches(n, op, text).ok_or_else(unsupported)? {
                    if rules.len() >= room {
                        return Err(too_many());
                    }
                    rules.push(field("album", "is", json!(id)));
                }
            }
            match rules.len() {
                0 => Err(format!("rule `{name} {op}` matches no imported collection")),
                1 => Ok(rules.remove(0)),
                _ => Ok(Rule::Group { group: RuleSet { mode: Match::Any, rules } }),
            }
        }
        "captureTime" | "touchTime" | "lastExportTimestamp" => {
            let target = match name {
                "captureTime" => "captureDate",
                "touchTime" => "editDate",
                _ => "lastExported",
            };
            match op {
                "==" => Ok(field(target, "is", json!(date(value).ok_or_else(unsupported)?))),
                ">" => Ok(field(target, "after", json!(date(value).ok_or_else(unsupported)?))),
                "<" => Ok(field(target, "before", json!(date(value).ok_or_else(unsupported)?))),
                "in" => {
                    let (a, b) = (date(value).ok_or_else(unsupported)?, date(c.get("value2")).ok_or_else(unsupported)?);
                    Ok(field(target, "between", json!([a, b])))
                }
                "inLast" | "notInLast" => {
                    let n = num(value).filter(|n| *n > 0.0).ok_or_else(unsupported)?;
                    let unit = match c.get("value_units").and_then(Lua::str).unwrap_or("days") {
                        u @ ("hours" | "days" | "weeks" | "months" | "years") => u.trim_end_matches('s').to_string(),
                        _ => return Err(unsupported()),
                    };
                    Ok(field(target, op, json!({"n": n, "unit": unit})))
                }
                // "is today", "is yesterday", "is in this week / month / year" [inferred operator names]
                op if lcc_catalog::rules::CALENDAR_OPS.contains(&op) => Ok(field(target, op, Value::Null)),
                _ => Err(unsupported()),
            }
        }
        "rating" | "isoSpeedRating" | "focalLength" => {
            let target = match name {
                "rating" => "rating",
                "isoSpeedRating" => "iso",
                _ => "focalLength",
            };
            let n = num(value).ok_or_else(unsupported)?;
            if op == "in" {
                let hi = num(c.get("value2")).ok_or_else(unsupported)?;
                return Ok(field(target, "between", json!([n, hi])));
            }
            let op = number_op(op).ok_or_else(unsupported)?;
            Ok(field(target, op, json!(n)))
        }
        "aperture" => aperture(op, num(value).ok_or_else(unsupported)?, num(c.get("value2"))).ok_or_else(unsupported),
        "pick" => {
            let flag = match num(value).map(|n| n as i64) {
                Some(1) => "pick",
                Some(-1) => "reject",
                Some(0) => "none",
                _ => return Err(unsupported()),
            };
            match op {
                "==" => Ok(field("flag", "is", json!(flag))),
                "!=" => Ok(field("flag", "isNot", json!(flag))),
                _ => Err(unsupported()),
            }
        }
        "labelColor" => {
            // Lightroom stores the five colours as numbers (Red 1 … Purple 5) and "none" / "custom" as text
            const COLOURS: [&str; 5] = ["red", "yellow", "green", "blue", "purple"];
            let label = match value {
                Some(Lua::Num(n)) if n.fract() == 0.0 && (1.0..=5.0).contains(n) => {
                    (*n as usize).checked_sub(1).and_then(|i| COLOURS.get(i)).copied()
                }
                Some(Lua::Str(s)) => {
                    let s = s.to_ascii_lowercase();
                    COLOURS.iter().copied().chain(["none"]).find(|l| *l == s)
                }
                _ => None,
            };
            choice("label", op, label.ok_or_else(unsupported)?).ok_or_else(unsupported)
        }
        // Has Edits: the user changed the settings. Has Adjustments: they differ from the camera default.
        // Is Proof and Device Depth have no field (nothing is stored per photo) and stay static.
        "edit"
        | "hasAdjustments"
        | "profileCorrections"
        | "removeChromaticAberration"
        | "hasPointColor"
        | "hdrEditMode"
        | "hasAI"
        | "hasGenAI"
        | "cropped"
        | "hasGPSData"
        | "flashFired"
        | "proxyStatus"
        | "snapshots" => {
            let target = match name {
                "edit" => "edited",
                "hasAdjustments" => "hasAdjustments",
                "profileCorrections" => "lensCorrections",
                "removeChromaticAberration" => "removeCa",
                "hasPointColor" => "hasPointColor",
                "hdrEditMode" => "hdrEdit",
                "hasAI" => "hasAi",
                "hasGenAI" => "hasGenAi",
                "cropped" => "cropped",
                "hasGPSData" => "hasGps",
                "proxyStatus" => "smartPreview",
                "snapshots" => "hasSnapshots",
                _ => "flash",
            };
            let yes = yes_no(op, value).ok_or_else(unsupported)?;
            Ok(field(target, "is", json!(yes)))
        }
        // Only the AI edits Cf records on the photo map; the Enhance ones (Raw Details, Super Resolution) make a
        // separate file, and Lens Blur, AI Look and the rest have no edit here, so they stay static.
        "aiEditStatus" => {
            let id = match value.and_then(Lua::str) {
                Some("denoise") => "denoise",
                Some("none") => "none",
                _ => return Err(unsupported()),
            };
            choice("aiEdit", op, id).ok_or_else(unsupported)
        }
        "maskTypeStatus" => {
            let id = match value.and_then(Lua::str) {
                Some(
                    v @ ("subject" | "sky" | "background" | "people" | "landscape" | "brush" | "colorRange" | "luminanceRange" | "depthRange"
                    | "none"),
                ) => v,
                Some("scribble") => "object",
                Some("linearGradient") => "linear",
                Some("radialGradient") => "radial",
                _ => return Err(unsupported()),
            };
            choice("maskType", op, id).ok_or_else(unsupported)
        }
        // "car" is content-aware remove, the only retouch kind seen stored: Cf's Remove and Content-Aware Fill modes
        "hasRetouch" => {
            if value.and_then(Lua::str) != Some("car") {
                return Err(unsupported());
            }
            let aware = vec![field("manualRemove", "is", json!("remove")), field("manualRemove", "is", json!("fill"))];
            match op {
                "==" => Ok(Rule::Group { group: RuleSet { mode: Match::Any, rules: aware } }),
                "!=" => Ok(Rule::Group { group: RuleSet { mode: Match::None, rules: aware } }),
                _ => Err(unsupported()),
            }
        }
        "developPreset" => {
            let id = value.and_then(Lua::str).filter(|v| ["default", "specified", "custom"].contains(v)).ok_or_else(unsupported)?;
            choice("developPreset", op, id).ok_or_else(unsupported)
        }
        "treatment" => {
            let id = match value.and_then(Lua::str) {
                Some("grayscale") => "monochrome",
                Some("color") => "color",
                _ => return Err(unsupported()),
            };
            choice("treatment", op, id).ok_or_else(unsupported)
        }
        "bitDepth" => number_rule("bitsPerChannel", op, c).ok_or_else(unsupported),
        // Lightroom stores the TIFF photometric number: 2 is RGB, 32803 a colour filter array; no other has been seen
        "colorMode" => {
            let id = match num(value) {
                Some(2.0) => "rgb",
                Some(32803.0) => "raw",
                _ => return Err(unsupported()),
            };
            choice("sourceColorMode", op, id).ok_or_else(unsupported)
        }
        "aspectRatio" => {
            let id = value.and_then(Lua::str).filter(|v| ["landscape", "portrait", "square"].contains(v)).ok_or_else(unsupported)?;
            choice("aspect", op, id).ok_or_else(unsupported)
        }
        // only "copyrighted" (`true`) is seen stored; the other states aren't known yet
        "copyrightState" => match (op, value) {
            ("==", Some(Lua::Bool(true))) => Ok(field("copyrightStatus", "is", json!("copyrighted"))),
            ("!=", Some(Lua::Bool(true))) => Ok(field("copyrightStatus", "isNot", json!("copyrighted"))),
            _ => Err(unsupported()),
        },
        "shutterSpeed" => shutter(op, num(value).ok_or_else(unsupported)?, num(c.get("value2"))).ok_or_else(unsupported),
        // the cropped sizes are the shown photo's; the plain names are the whole frame
        "longEdgeCropped" | "shortEdgeCropped" | "widthCropped" | "heightCropped" | "megapixelsCropped" => {
            number_rule(name.trim_end_matches("Cropped"), op, c).ok_or_else(unsupported)
        }
        "longEdge" | "shortEdge" | "width" | "height" | "megapixels" => number_rule(&format!("{name}Uncropped"), op, c).ok_or_else(unsupported),
        "fileFormat" => {
            let raw = value.and_then(Lua::str).unwrap_or_default();
            let raw_upper = raw.to_ascii_uppercase();
            // Lightroom's codes that are more than one value here. A photo read from its file carries the file's format
            // (`JPEG`, `TIF`); one added from the catalog alone may carry Lightroom's code (`JPG`, `TIFF`, `VIDEO`).
            let mut any_of = match raw_upper.as_str() {
                // Lightroom's generic "RAW" is every proprietary raw (ARW, NEF, CR2, …), apart from DNG
                "RAW" => vec![Rule::Group {
                    group: RuleSet { mode: Match::All, rules: vec![field("kind", "is", json!("raw")), field("format", "isNot", json!("dng"))] },
                }],
                "JPG" => vec![field("format", "is", json!("JPEG")), field("format", "is", json!("JPG"))],
                "TIFF" => vec![field("format", "is", json!("TIF")), field("format", "is", json!("TIFF"))],
                // a video's format is its container's (MOV, MP4, …)
                "VIDEO" => vec![field("kind", "is", json!("video"))],
                _ => return text_rule("format", op, raw).ok_or_else(unsupported),
            };
            let positive = op == "==" || (op.is_empty() && raw_upper == "RAW");
            match op {
                "!=" => Ok(Rule::Group { group: RuleSet { mode: Match::None, rules: any_of } }),
                _ if !positive => Err(unsupported()),
                _ if any_of.len() == 1 => Ok(any_of.remove(0)),
                _ => Ok(Rule::Group { group: RuleSet { mode: Match::Any, rules: any_of } }),
            }
        }
        _ => {
            let target = match name {
                "keywords" => "keywords",
                "filename" => "fileName",
                "camera" => "camera",
                "lens" => "lens",
                "title" => "title",
                "caption" => "caption",
                "copyname" | "copyName" => "copyName",
                // the service's or the published collection's name; a photo's publish links decide, as in Lightroom
                "publishedVia" => "publishedVia",
                "publishCollection" => "publishCollection",
                "creator" => "creator",
                "copyright" => "copyright",
                "city" => "city",
                "country" => "country",
                // Lightroom's `location` is its Sublocation; Cf's `location` also searches city, state and country
                "location" => "sublocation",
                "cameraSN" => "cameraSerial",
                "colorProfile" => "sourceColorProfile",
                "altText" => "altText",
                "extDescr" => "extendedDescription",
                "labelText" => "labelText",
                "folder" => "folder",
                "all" | "metadata" => "text",
                "iptc" => "iptcText",
                "exif" => "exifText",
                "state" => "state",
                _ => return Err(unsupported()),
            };
            // Lightroom's Folder tests the names of the folders a photo is in, its own and the ones above it (a photo in
            // `Trip 2017/extras/` is in a "begins with Trip 20" collection); Cf's holds the folder's whole path. So a
            // substring test carries over, and "begins with X" is a folder in the path whose name starts with X: the
            // path contains `/X`. Any Searchable Text has no empty or exact test.
            let allowed: &[&str] = match target {
                "folder" => &["all", "words", "any", "beginsWith"],
                "text" | "iptcText" | "exifText" => &["all", "words", "any", "noneOf"],
                // Lightroom offers only is, is not, is empty and isn't empty, and its text is the standard name; a
                // name the person gave a label isn't one Cf's field holds
                "labelText" => &["==", "!=", "empty", "notEmpty"],
                _ => &[],
            };
            if !allowed.is_empty() && !allowed.contains(&op) {
                return Err(unsupported());
            }
            if target == "labelText" && matches!(op, "==" | "!=") {
                let named = value.and_then(Lua::str).unwrap_or_default().to_ascii_lowercase();
                if !["red", "yellow", "green", "blue", "purple"].contains(&named.as_str()) {
                    return Err(unsupported());
                }
            }
            let text = value.and_then(Lua::str).unwrap_or_default();
            if target == "folder" && op == "beginsWith" {
                let name = text.trim().trim_matches(['/', '\\']);
                return if name.is_empty() { Err(unsupported()) } else { Ok(field("folder", "contains", json!(format!("/{name}")))) };
            }
            // A folder's "contains" takes the whole text as a phrase, where the other text fields' takes each word:
            // Lightroom's "contains words" asks for each.
            let op = if target == "folder" && op == "words" { "all" } else { op };
            text_rule(target, op, text).ok_or_else(unsupported)
        }
    }
}

fn text_rule(target: &str, op: &str, value: &str) -> Option<Rule> {
    let words: Vec<&str> = value.split_whitespace().collect();
    let keywords = target == "keywords";
    let rule = match op {
        "empty" => field(target, "isEmpty", Value::Null),
        "notEmpty" => field(target, "isNotEmpty", Value::Null),
        _ if words.is_empty() => return None,
        // Every word must appear: what "contains" already means here.
        // "all": each word must appear (as a separate keyword); "words": one keyword contains all
        "all" if words.len() == 1 => field(target, "contains", json!(value)),
        "all" => Rule::Group { group: RuleSet { mode: Match::All, rules: words.iter().map(|w| field(target, "contains", json!(w))).collect() } },
        "words" => field(target, "contains", json!(value)),
        "any" if words.len() == 1 => field(target, "contains", json!(value)),
        "any" => Rule::Group { group: RuleSet { mode: Match::Any, rules: words.iter().map(|w| field(target, "contains", json!(w))).collect() } },
        "noneOf" => {
            Rule::Group { group: RuleSet { mode: Match::All, rules: words.iter().map(|w| field(target, "notContains", json!(w))).collect() } }
        }
        "beginsWith" => field(target, "startsWith", json!(value)),
        "endsWith" if !keywords => field(target, "endsWith", json!(value)),
        "==" => field(target, "is", json!(value)),
        "!=" if !keywords => field(target, "isNot", json!(value)),
        _ => return None,
    };
    Some(rule)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_collection_and_date_rules() {
        let cols = [("Italy 2024", AlbumId(1)), ("France 2024", AlbumId(2)), ("Family", AlbumId(3))];
        let set = smart_rules(
            r#"s = { { criteria = "collection", operation = "all", value = "2024" },
                     { criteria = "collection", operation = "beginsWith", value = "fam" },
                     { criteria = "captureTime", operation = "in", value = "2024-01-01", value2 = "2024-12-31" },
                     { criteria = "touchTime", operation = "inLast", value = 3, value_units = "weeks" },
                     { criteria = "captureTime", operation = ">", value = "2023-06-01T10:00:00" },
                     { criteria = "touchTime", operation = "thisWeek" },
                     combine = "intersect" }"#,
            &cols,
        )
        .unwrap();
        let Rule::Group { group } = &set.rules[0] else { panic!() };
        assert_eq!(group.rules, vec![field("album", "is", json!(AlbumId(1))), field("album", "is", json!(AlbumId(2)))]);
        assert_eq!(set.rules[1], field("album", "is", json!(AlbumId(3))));
        assert_eq!(set.rules[2], field("captureDate", "between", json!(["2024-01-01", "2024-12-31"])));
        assert_eq!(set.rules[3], field("editDate", "inLast", json!({"n": 3.0, "unit": "week"})));
        assert_eq!(set.rules[4], field("captureDate", "after", json!("2023-06-01")));
        assert_eq!(set.rules[5], field("editDate", "thisWeek", Value::Null));
        for bad in [
            r#"s = { { criteria = "collection", operation = "all", value = "spain" } }"#,
            r#"s = { { criteria = "captureTime", operation = "==", value = "last tuesday" } }"#,
            r#"s = { { criteria = "touchTime", operation = "inLast", value = 2, value_units = "fortnights" } }"#,
        ] {
            assert!(smart_rules(bad, &cols).is_err(), "{bad}");
        }
    }

    #[test]
    fn maps_common_rules_and_groups() {
        let set = smart_rules(
            r#"s = { { criteria = "rating", operation = ">=", value = 3, value2 = 0 },
                     { criteria = "pick", operation = "==", value = 1 },
                     { criteria = "keywords", operation = "any", value = "italy france" },
                     { { criteria = "labelColor", operation = "==", value = "red" },
                       { criteria = "isoSpeedRating", operation = "in", value = 100, value2 = 800 },
                       combine = "union" },
                     combine = "intersect" }"#,
            &[],
        )
        .unwrap();
        assert_eq!(set.mode, Match::All);
        assert_eq!(set.rules.len(), 4);
        assert_eq!(set.rules[0], field("rating", "gte", json!(3.0)));
        assert_eq!(set.rules[1], field("flag", "is", json!("pick")));
        let Rule::Group { group } = &set.rules[2] else { panic!() };
        assert_eq!(group.mode, Match::Any);
        let Rule::Group { group } = &set.rules[3] else { panic!() };
        assert_eq!(group.rules[1], field("iso", "between", json!([100.0, 800.0])));
        let cat = lcc_catalog::Catalog::default();
        let mut tmp = cat;
        let id = tmp.alloc_album_id();
        let mut album = lcc_catalog::Album::new(id, "s");
        album.smart = Some(Box::new(lcc_catalog::Filter { rule_set: Some(set), ..Default::default() }));
        assert!(tmp.album_filter_problem(album.smart.as_deref().unwrap(), None).is_none());
    }

    #[test]
    fn unexpressible_rules_are_reported_not_guessed() {
        for bad in [
            r#"s = { { criteria = "metadataStatus", operation = "==", value = "x" }, combine = "intersect" }"#,
            r#"s = { { criteria = "rating", operation = "~", value = 3 } }"#,
            r#"s = { combine = "intersect" }"#,
            r#"s = { { criteria = "rating", operation = ">=", value = "abc" } }"#,
            "not lua at all {",
        ] {
            assert!(smart_rules(bad, &[]).is_err(), "{bad}");
        }
    }

    /// Label Text maps for the five standard names and for empty / not empty; a name the person gave a label is not
    /// one Cf's field holds, and Lightroom offers no other operator for it, so those stay static. Job, Metadata
    /// Status, Plug-in Metadata and Is DNG With Fast Load Data have no Cf field and stay static too.
    #[test]
    fn label_text_and_the_criteria_without_a_field() {
        for (rule, want) in [
            (r#"criteria = "labelText", operation = "==", value = "Red""#, Some(("labelText", "is", json!("Red")))),
            (r#"criteria = "labelText", operation = "!=", value = "Purple""#, Some(("labelText", "isNot", json!("Purple")))),
            (r#"criteria = "labelText", operation = "empty", value = """#, Some(("labelText", "isEmpty", Value::Null))),
            (r#"criteria = "labelText", operation = "notEmpty", value = """#, Some(("labelText", "isNotEmpty", Value::Null))),
            (r#"criteria = "labelText", operation = "==", value = "Hero""#, None),
            (r#"criteria = "labelText", operation = "beginsWith", value = "Re""#, None),
            (r#"criteria = "jobIdentifier", operation = "==", value = "JOB-042""#, None),
            (r#"criteria = "metadataStatus", operation = "==", value = "changedOnDisk""#, None),
            (r#"criteria = "allPluginMetadata", operation = "any", value = "test""#, None),
            (r#"criteria = "fastLoadDNG", operation = "isTrue", value = true"#, None),
        ] {
            let got = smart_rules(&format!("s = {{ {{ {rule} }}, combine = \"intersect\" }}"), &[]);
            match want {
                Some((f, op, v)) => assert_eq!(got.unwrap().rules, vec![field(f, op, v)], "{rule}"),
                None => assert!(got.is_err(), "{rule} stays static"),
            }
        }
    }

    #[test]
    fn deep_nesting_is_bounded() {
        let mut s = String::from("{ criteria = \"rating\", operation = \">=\", value = 1 }");
        for _ in 0..40 {
            s = format!("{{ {s} }}");
        }
        assert!(smart_rules(&s, &[]).is_err());
    }

    #[test]
    fn keywords_contains_all_splitted() {
        // "all" must create separate keyword rules joined by All, not one rule
        // matching a single keyword containing the whole string.
        let set = smart_rules(r#"s = { { criteria = "keywords", operation = "all", value = "beach sunset" } }"#, &[]).unwrap();
        let Rule::Group { group } = &set.rules[0] else { panic!("expected All group") };
        assert_eq!(group.mode, Match::All);
        assert_eq!(group.rules.len(), 2);
        assert_eq!(group.rules[0], field("keywords", "contains", json!("beach")));
        assert_eq!(group.rules[1], field("keywords", "contains", json!("sunset")));
    }

    #[test]
    fn fileformat_raw_maps_to_kind_raw_without_dng() {
        // Lightroom's generic "RAW" must map to kind=raw, not format=RAW, and leaves DNG out.
        let set = smart_rules(r#"s = { { criteria = "fileFormat", operation = "==", value = "RAW" } }"#, &[]).unwrap();
        let Rule::Group { group } = &set.rules[0] else { panic!("expected a group") };
        assert_eq!(group.rules, vec![field("kind", "is", json!("raw")), field("format", "isNot", json!("dng"))]);
    }

    #[test]
    fn fileformat_jpeg_stays_as_format() {
        // Specific formats (JPEG, TIFF, …) still map to the format field.
        let set = smart_rules(r#"s = { { criteria = "fileFormat", operation = "==", value = "JPEG" } }"#, &[]).unwrap();
        assert_eq!(set.rules[0], field("format", "is", json!("JPEG")));
    }

    #[test]
    fn aperture_apex_converted_to_fnumber_with_rounding_tolerance() {
        // APEX 6 = f/8 (f-number = 2^(APEX/2)); the catalog's rounded APEX values need a band, not an exact match.
        let set = smart_rules(r#"s = { { criteria = "aperture", operation = "==", value = 6 } }"#, &[]).unwrap();
        let Rule::Field { op, value, .. } = &set.rules[0] else { panic!("expected Field rule") };
        let (lo, hi) = (value[0].as_f64().unwrap(), value[1].as_f64().unwrap());
        assert_eq!(op, "between");
        assert!(lo < 8.0 && 8.0 < hi && hi < 8.2, "{lo} {hi}");
    }

    #[test]
    fn aperture_range_apex_converted() {
        // Range endpoints must also be converted.
        let set = smart_rules(r#"s = { { criteria = "aperture", operation = "in", value = 6, value2 = 8 } }"#, &[]).unwrap();
        let Rule::Field { value, .. } = &set.rules[0] else { panic!("expected Field rule") };
        assert!((value[0].as_f64().unwrap() - 8.0).abs() < 0.1); // APEX 6 -> f/8
        assert!((value[1].as_f64().unwrap() - 16.0).abs() < 0.2); // APEX 8 -> f/16
    }

    /// Lightroom's "folder begins with" tests every folder the photo is in, the one above too: here a photo in a
    /// subfolder of `Trip 2017` is in, and a folder whose name only contains the text further on is out.
    #[test]
    fn folder_begins_with_matches_a_folder_in_the_path_by_its_name() {
        use lcc_catalog::{Catalog, Photo, PhotoId, Source};
        let set = smart_rules(r#"s = { { criteria = "folder", operation = "beginsWith", value = "Trip 20" }, combine = "intersect" }"#, &[]).unwrap();
        let cat = Catalog::new();
        let at = |path: &str| {
            let p = Photo::new(PhotoId(1), Source::File { path: path.into() }, "a.jpg", "JPEG", 10, 10, "2026-01-01T00:00:00");
            set.matches(&p, &cat)
        };
        assert!(at("/Photos/Trip 2017/a.jpg"), "its own folder");
        assert!(at("/Photos/Trip 2017/extras/a.jpg"), "a subfolder of one");
        assert!(at("D:\\Photos\\trip 2024\\a.jpg"), "either separator, any case");
        assert!(!at("/Photos/Old Trip 2017/a.jpg"), "a name that only contains it");
        assert!(!at("/Photos/Trip 1999/a.jpg"), "a name that doesn't begin with it");
        assert!(!at("/Photos/a Trip 2017.jpg"), "the file name isn't a folder");
    }

    /// One table for the newer criteria: a rule Lightroom stores, and either the rule it
    /// imports to (field, operator, value) or `None` when it stays a static collection.
    #[test]
    fn criteria_map_to_their_fields_or_stay_static() {
        type Row = (&'static str, Option<(&'static str, &'static str, Value)>);
        let rows: Vec<Row> = vec![
            (r#"criteria = "cameraSN", operation = "==", value = "122022003385""#, Some(("cameraSerial", "is", json!("122022003385")))),
            (r#"criteria = "altText", operation = "empty", value = """#, Some(("altText", "isEmpty", Value::Null))),
            (r#"criteria = "location", operation = "==", value = "Marina""#, Some(("sublocation", "is", json!("Marina")))),
            (r#"criteria = "folder", operation = "any", value = "images""#, Some(("folder", "contains", json!("images")))),
            (r#"criteria = "folder", operation = "==", value = "images""#, None),
            (r#"criteria = "folder", operation = "beginsWith", value = "Trip 20""#, Some(("folder", "contains", json!("/Trip 20")))),
            (r#"criteria = "folder", operation = "beginsWith", value = " ""#, None),
            (r#"criteria = "all", operation = "words", value = "calm""#, Some(("text", "contains", json!("calm")))),
            (r#"criteria = "metadata", operation = "any", value = "calm""#, Some(("text", "contains", json!("calm")))),
            (r#"criteria = "all", operation = "empty", value = """#, None),
            (r#"criteria = "hasGPSData", operation = "==", value = true"#, Some(("hasGps", "is", json!(true)))),
            (r#"criteria = "hasGPSData", operation = "!=", value = true"#, Some(("hasGps", "is", json!(false)))),
            (r#"criteria = "flashFired", operation = "==", value = true"#, Some(("flash", "is", json!(true)))),
            (r#"criteria = "flashFired", operation = "!=", value = true"#, Some(("flash", "is", json!(false)))),
            (r#"criteria = "flashFired", operation = "==""#, None),
            (r#"criteria = "cropped", operation = "isTrue", value = true"#, Some(("cropped", "is", json!(true)))),
            (r#"criteria = "cropped", operation = "isFalse", value = true"#, Some(("cropped", "is", json!(false)))),
            (r#"criteria = "edit", operation = "isTrue", value = true"#, Some(("edited", "is", json!(true)))),
            (r#"criteria = "hasAdjustments", operation = "isTrue", value = true"#, Some(("hasAdjustments", "is", json!(true)))),
            (r#"criteria = "developPreset", operation = "!=", value = "custom""#, Some(("developPreset", "isNot", json!("custom")))),
            (r#"criteria = "developPreset", operation = "==", value = "other""#, None),
            (r#"criteria = "isProofCopy", operation = "isTrue", value = true"#, None),
            (r#"criteria = "aiEditStatus", operation = "!=", value = "denoise""#, Some(("aiEdit", "isNot", json!("denoise")))),
            (r#"criteria = "aiEditStatus", operation = "==", value = "rawDetails""#, None),
            (r#"criteria = "aiUpdateRequiredStatus", operation = "==", value = "denoise""#, None),
            (r#"criteria = "maskTypeStatus", operation = "!=", value = "sky""#, Some(("maskType", "isNot", json!("sky")))),
            (r#"criteria = "maskTypeStatus", operation = "==", value = "unknown""#, None),
            (r#"criteria = "hasRetouch", operation = "==", value = "other""#, None),
            (r#"criteria = "treatment", operation = "==", value = "grayscale""#, Some(("treatment", "is", json!("monochrome")))),
            (r#"criteria = "treatment", operation = "!=", value = "grayscale""#, Some(("treatment", "isNot", json!("monochrome")))),
            (r#"criteria = "treatment", operation = "==", value = "sepia""#, None),
            (r#"criteria = "aspectRatio", operation = "!=", value = "landscape""#, Some(("aspect", "isNot", json!("landscape")))),
            (r#"criteria = "aspectRatio", operation = "==", value = "wide""#, None),
            (r#"criteria = "copyrightState", operation = "==", value = true"#, Some(("copyrightStatus", "is", json!("copyrighted")))),
            (r#"criteria = "copyrightState", operation = "==", value = "unknown""#, None),
            (r#"criteria = "longEdgeCropped", operation = ">=", value = 4000"#, Some(("longEdge", "gte", json!(4000.0)))),
            (r#"criteria = "shortEdgeCropped", operation = "<", value = 3000"#, Some(("shortEdge", "lt", json!(3000.0)))),
            (r#"criteria = "megapixelsCropped", operation = ">", value = 10"#, Some(("megapixels", "gt", json!(10.0)))),
            (r#"criteria = "bitDepth", operation = "==", value = 16"#, Some(("bitsPerChannel", "is", json!(16.0)))),
            (r#"criteria = "bitDepth", operation = ">", value = 8"#, Some(("bitsPerChannel", "gt", json!(8.0)))),
            (r#"criteria = "colorMode", operation = "==", value = 2"#, Some(("sourceColorMode", "is", json!("rgb")))),
            (r#"criteria = "colorMode", operation = "!=", value = 32803"#, Some(("sourceColorMode", "isNot", json!("raw")))),
            (r#"criteria = "colorMode", operation = "==", value = 5"#, None),
            (r#"criteria = "colorProfile", operation = "any", value = "sRGB""#, Some(("sourceColorProfile", "contains", json!("sRGB")))),
            (r#"criteria = "colorProfile", operation = "==", value = "Display P3""#, Some(("sourceColorProfile", "is", json!("Display P3")))),
            (r#"criteria = "widthCropped", operation = ">", value = 3000"#, Some(("width", "gt", json!(3000.0)))),
            (r#"criteria = "heightCropped", operation = "<", value = 4000"#, Some(("height", "lt", json!(4000.0)))),
            (r#"criteria = "longEdge", operation = ">=", value = 4000"#, Some(("longEdgeUncropped", "gte", json!(4000.0)))),
            (r#"criteria = "shortEdge", operation = "<", value = 3000"#, Some(("shortEdgeUncropped", "lt", json!(3000.0)))),
            (r#"criteria = "width", operation = ">", value = 3000"#, Some(("widthUncropped", "gt", json!(3000.0)))),
            (r#"criteria = "height", operation = "<", value = 4000"#, Some(("heightUncropped", "lt", json!(4000.0)))),
            (r#"criteria = "megapixels", operation = ">", value = 10"#, Some(("megapixelsUncropped", "gt", json!(10.0)))),
            (
                r#"criteria = "lastExportTimestamp", operation = "inLast", value = 3"#,
                Some(("lastExported", "inLast", json!({"n": 3.0, "unit": "day"}))),
            ),
            (r#"criteria = "likes", operation = "isTrue", value = true"#, None),
            (r#"criteria = "comments", operation = "isTrue", value = true"#, None),
            (r#"criteria = "labelColor", operation = "==", value = 1"#, Some(("label", "is", json!("red")))),
            (r#"criteria = "labelColor", operation = "==", value = 2"#, Some(("label", "is", json!("yellow")))),
            (r#"criteria = "labelColor", operation = "==", value = 3"#, Some(("label", "is", json!("green")))),
            (r#"criteria = "labelColor", operation = "==", value = 4"#, Some(("label", "is", json!("blue")))),
            (r#"criteria = "labelColor", operation = "!=", value = 5"#, Some(("label", "isNot", json!("purple")))),
            (r#"criteria = "labelColor", operation = "==", value = "none""#, Some(("label", "is", json!("none")))),
            (r#"criteria = "labelColor", operation = "==", value = "custom""#, None),
            (r#"criteria = "labelColor", operation = "==", value = 6"#, None),
        ];
        let cat = lcc_catalog::Catalog::default();
        for (text, want) in rows {
            let got = smart_rules(&format!("s = {{ {{ {text} }} }}"), &[]);
            match want {
                Some((f, op, v)) => {
                    let set = got.unwrap_or_else(|e| panic!("{text}: {e}"));
                    assert_eq!(set.rules, vec![field(f, op, v)], "{text}");
                    assert!(set.check(&cat).is_empty(), "{text}: the rule must pass Cf's own check");
                }
                None => assert!(got.is_err(), "{text} stays static"),
            }
        }
    }

    #[test]
    fn shutter_speed_is_converted_from_log2_of_one_over_seconds() {
        // 6.643856 stored = 1/100 s; a larger stored value is a faster shutter, so the comparison flips
        let band = |s: &str| match &smart_rules(s, &[]).unwrap().rules[0] {
            Rule::Field { op, value, .. } => (op.clone(), value.clone()),
            other => panic!("{other:?}"),
        };
        let (op, v) = band(r#"s = { { criteria = "shutterSpeed", operation = "==", value = 6.643856, value2 = 0 } }"#);
        assert_eq!(op, "between");
        let (lo, hi) = (v[0].as_f64().unwrap(), v[1].as_f64().unwrap());
        assert!(lo < 0.01 && 0.01 < hi && hi - lo < 0.0002, "{lo} {hi}");
        let (op, v) = band(r#"s = { { criteria = "shutterSpeed", operation = ">", value = 6.643856 } }"#);
        assert_eq!(op, "lt", "faster than 1/100 s is fewer seconds");
        assert!(v.as_f64().unwrap() < 0.01);
        let (op, _) = band(r#"s = { { criteria = "shutterSpeed", operation = "<=", value = 6.643856 } }"#);
        assert_eq!(op, "gte");
        // 3.321928 = 1/10 s, 13.287712 = 1/10000 s
        let (op, v) = band(r#"s = { { criteria = "shutterSpeed", operation = "in", value = 3.321928, value2 = 13.287712 } }"#);
        assert_eq!(op, "between");
        assert!((v[0].as_f64().unwrap() - 0.0001).abs() < 1e-6 && (v[1].as_f64().unwrap() - 0.1).abs() < 1e-3, "{v}");
        let set = smart_rules(r#"s = { { criteria = "shutterSpeed", operation = "!=", value = 6.643856 } }"#, &[]).unwrap();
        assert!(matches!(&set.rules[0], Rule::Group { group } if group.mode == Match::None));
    }

    #[test]
    fn text_operators_lightroom_does_not_offer_still_map_when_a_catalog_carries_them() {
        for (text, f, op) in [
            (r#"criteria = "filename", operation = "==", value = "a.jpg""#, "fileName", "is"),
            (r#"criteria = "filename", operation = "!=", value = "a.jpg""#, "fileName", "isNot"),
            (r#"criteria = "title", operation = "empty", value = """#, "title", "isEmpty"),
            (r#"criteria = "title", operation = "notEmpty", value = """#, "title", "isNotEmpty"),
        ] {
            let set = smart_rules(&format!("s = {{ {{ {text} }} }}"), &[]).unwrap();
            let Rule::Field { field, op: got, .. } = &set.rules[0] else { panic!("{text}") };
            assert_eq!((field.as_str(), got.as_str()), (f, op), "{text}");
        }
    }

    /// "File Type is JPG / TIFF / Video" find those files however their format was written here: a photo read from its
    /// file carries `JPEG` or `TIF`, one added from the catalog alone carries Lightroom's own code (`JPG`, `TIFF`,
    /// `VIDEO`), and a video's format is its container. "Is not" leaves all of those out.
    #[test]
    fn file_type_rules_select_the_photos_of_that_type() {
        use MediaKind::{Image, Raw, Video};
        use lcc_catalog::{Catalog, MediaKind, Photo, PhotoId, Source};
        let cat = Catalog::new();
        let photos = [
            ("JPEG", Image),
            ("JPG", Image),
            ("TIF", Image),
            ("TIFF", Image),
            ("MOV", Video),
            ("MP4", Video),
            ("VIDEO", Video),
            ("PNG", Image),
            ("ARW", Raw),
        ];
        for (code, of_that_type) in [
            ("JPG", &["JPEG", "JPG"][..]),
            ("jpg", &["JPEG", "JPG"]),
            ("TIFF", &["TIF", "TIFF"]),
            ("VIDEO", &["MOV", "MP4", "VIDEO"]),
            ("PNG", &["PNG"]),
        ] {
            for (operation, wanted) in [("==", true), ("!=", false)] {
                let rule = format!(r#"s = {{ {{ criteria = "fileFormat", operation = "{operation}", value = "{code}" }} }}"#);
                let set = smart_rules(&rule, &[]).unwrap();
                assert!(set.check(&cat).is_empty(), "{rule}");
                for (format, kind) in photos {
                    let mut p = Photo::new(PhotoId(1), Source::File { path: "/p/a".into() }, "a", format, 10, 10, "2026-01-01T00:00:00");
                    p.kind = kind;
                    assert_eq!(set.matches(&p, &cat), of_that_type.contains(&format) == wanted, "{code} {operation}: {format}");
                }
            }
        }
        // an operator Lightroom doesn't offer for a file type stays static
        for code in ["JPG", "TIFF", "VIDEO"] {
            let rule = format!(r#"s = {{ {{ criteria = "fileFormat", operation = "beginsWith", value = "{code}" }} }}"#);
            assert!(smart_rules(&rule, &[]).is_err(), "{rule}");
        }
    }

    /// The same, from a catalog whose originals are real files that are read as they are imported.
    #[test]
    fn file_type_albums_hold_the_imported_files_of_that_type() {
        use lcc_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, TiffCompression};

        use crate::lightroom_fixture::{Field, Table, catalog_with, text};
        let root = lcc_testkit::TempDir::new("lc-engine-lrsmart-types");
        let codes = [("1.jpg", "jpg", "JPG"), ("2.tif", "tif", "TIFF"), ("3.png", "png", "PNG"), ("4.mov", "mov", "VIDEO")];
        let lr = catalog_with(&root, "f", 4, |t| {
            for (i, (file, ext, format)) in codes.iter().enumerate() {
                t[2].rows[i][3] = text(ext);
                t[2].rows[i][5] = text(file);
                t[3].rows[i][2] = text(format);
            }
            let rules: Vec<(i64, &str, &str)> =
                vec![(10, "==", "JPG"), (11, "==", "TIFF"), (12, "==", "VIDEO"), (13, "!=", "JPG"), (14, "!=", "TIFF"), (15, "!=", "VIDEO")];
            let collections = t.iter_mut().find(|t| t.name == "AgLibraryCollection").unwrap();
            for (id, op, code) in &rules {
                let row = vec![Field::Integer(*id), text("com.adobe.ag.library.smart_collection"), text(&format!("{op} {code}")), Field::Null];
                collections.rows.push(row);
            }
            t.push(Table {
                name: "AgLibraryCollectionContent",
                columns: "id_local INTEGER PRIMARY KEY, collection, content, owningModule",
                rows: rules
                    .iter()
                    .map(|(id, op, code)| {
                        let content =
                            format!(r#"s = {{ {{ criteria = "fileFormat", operation = "{op}", value = "{code}" }}, combine = "intersect" }}"#);
                        vec![Field::Integer(*id), Field::Integer(*id), text(&content), text("ag.library.smart_collection")]
                    })
                    .collect(),
            });
        });
        let rgb = vec![90u8; 16 * 16 * 3];
        let image = EncodeImage::new(16, 16, 3, Samples::U8(&rgb));
        let meta = EncodeMeta::default();
        let photos = root.join("originals-f").join("Photos");
        std::fs::write(photos.join("1.jpg"), lcc_codecs::encode_jpeg(&image, 90, ChromaSubsampling::S420, &meta).unwrap()).unwrap();
        std::fs::write(photos.join("2.tif"), lcc_codecs::encode_tiff(&image, TiffCompression::None, &meta).unwrap()).unwrap();
        std::fs::write(photos.join("3.png"), lcc_codecs::encode_png(&image, &meta).unwrap()).unwrap();
        std::fs::write(photos.join("4.mov"), b"not a movie").unwrap();
        let mut s = crate::Session::new().with_fs();
        let report = crate::lightroom_catalog::import(&mut s, &lr, false).unwrap();
        let holds = |album: &str| {
            let a = s.catalog.albums().find(|a| a.name == album).unwrap_or_else(|| panic!("{album}: {report}"));
            assert!(a.is_smart(), "{album}");
            let mut names: Vec<String> = s.catalog.album_photos(a.id).iter().map(|p| s.catalog.photo(*p).unwrap().file_name.clone()).collect();
            names.sort();
            names
        };
        assert_eq!(holds("== JPG"), ["1.jpg"]);
        assert_eq!(holds("== TIFF"), ["2.tif"]);
        assert_eq!(holds("== VIDEO"), ["4.mov"]);
        assert_eq!(holds("!= JPG"), ["2.tif", "3.png", "4.mov"]);
        assert_eq!(holds("!= TIFF"), ["1.jpg", "3.png", "4.mov"]);
        assert_eq!(holds("!= VIDEO"), ["1.jpg", "2.tif", "3.png"]);
    }

    /// Criteria times matching collections is capped: a rule set past the cap stays static with the reason, never a
    /// shortened one. At the cap it converts.
    #[test]
    fn a_smart_collection_past_the_condition_cap_is_refused_whole() {
        let names: Vec<String> = (0..500).map(|i| format!("a{i}")).collect();
        let collections: Vec<(&str, AlbumId)> = names.iter().zip(1..).map(|(n, i)| (n.as_str(), AlbumId(i))).collect();
        let each = r#"{ criteria = "collection", operation = "all", value = "a" },"#;
        let rule = r#"{ criteria = "rating", operation = ">=", value = 1 },"#;
        let converted = |lua: &str| smart_rules(lua, &collections).map(|set| leaves(&set));
        assert_eq!(converted(&format!("s = {{ {} }}", each.repeat(10))), Ok(5_000));
        for over in [
            format!("s = {{ {} {rule} }}", each.repeat(10)),
            format!("s = {{ {rule} {} }}", each.repeat(10)),
            format!("s = {{ {} {{ {rule} }} }}", each.repeat(10)),
            format!("s = {{ {} }}", each.repeat(1_000)),
        ] {
            let why = converted(&over).unwrap_err();
            assert!(why.contains("more than 5000 conditions"), "{why}");
        }
        // one criterion with many words is as many conditions
        for operation in ["any", "all", "noneOf"] {
            let target = if operation == "noneOf" { "all" } else { "keywords" };
            let words = |n: usize| format!(r#"s = {{ {{ criteria = "{target}", operation = "{operation}", value = "{}" }} }}"#, "w ".repeat(n));
            assert_eq!(converted(&words(5_000)), Ok(5_000), "{operation}");
            assert!(converted(&words(5_001)).is_err(), "{operation}");
            assert!(converted(&words(300_000)).is_err(), "{operation}");
        }
        // words in a folder's name are each a condition too
        let folder = format!(r#"s = {{ {{ criteria = "folder", operation = "words", value = "{}" }} }}"#, "w ".repeat(5_001));
        assert!(converted(&folder).is_err());
    }

    fn leaves(set: &RuleSet) -> usize {
        set.rules.iter().map(|r| if let Rule::Group { group } = r { leaves(group) } else { 1 }).sum()
    }

    /// Lightroom's "contains words" on the folder: each word is in the folders' names, in any order, as it is for the
    /// other text fields. One rule for the whole text would ask for it as a phrase.
    #[test]
    fn folder_contains_words_asks_for_each_word() {
        use lcc_catalog::{Catalog, Photo, PhotoId, Source};
        let cat = Catalog::new();
        for operation in ["words", "all"] {
            let rule = format!(r#"s = {{ {{ criteria = "folder", operation = "{operation}", value = "Trip 2017" }} }}"#);
            let set = smart_rules(&rule, &[]).unwrap();
            let at = |path: &str| {
                set.matches(&Photo::new(PhotoId(1), Source::File { path: path.into() }, "a.jpg", "JPEG", 10, 10, "2026-01-01T00:00:00"), &cat)
            };
            assert!(at("/Photos/2017/Trip/a.jpg"), "{operation}: the words apart");
            assert!(at("/Photos/Trip 2017/a.jpg"), "{operation}");
            assert!(!at("/Photos/Trip/a.jpg"), "{operation}: one word is missing");
        }
    }

    /// An import's smart collections are capped together too: each within its own cap, a catalog can hold any number.
    #[test]
    fn the_smart_collections_of_one_import_are_capped_together() {
        use crate::lightroom_albums::NewSmartAlbums;
        let cat = lcc_catalog::Catalog::default();
        let rules = RuleSet { mode: Match::All, rules: vec![field("rating", "gte", json!(1.0)); 5_000] };
        let mut new = NewSmartAlbums::default();
        for i in 0..20 {
            new.filter(&cat, AlbumId(i), rules.clone()).unwrap();
        }
        let why = new.filter(&cat, AlbumId(20), rules).unwrap_err();
        assert!(why.contains("100000 conditions together"), "{why}");
        // a small one after that is still refused: the total only grows
        let one = RuleSet { mode: Match::All, rules: vec![field("rating", "gte", json!(1.0))] };
        assert!(new.filter(&cat, AlbumId(21), one).is_err());
    }

    /// A smart collection over the cap is named in the import's warnings and comes across as a regular album.
    #[test]
    fn an_over_cap_smart_collection_is_reported_by_name() {
        use crate::lightroom_fixture::{Field, Table, catalog_with, text};
        let root = lcc_testkit::TempDir::new("lc-engine-lrsmart-cap");
        // (the test catalog's writer keeps each table on one page: the product of many short criteria and collections)
        let lr = catalog_with(&root, "c", 1, |t| {
            let collections = t.iter_mut().find(|t| t.name == "AgLibraryCollection").unwrap();
            let (plain, smart) = ("com.adobe.ag.library.collection", "com.adobe.ag.library.smart_collection");
            for i in 0..64 {
                collections.rows.push(vec![Field::Integer(100 + i), text(plain), text(&format!("t{i}")), Field::Null]);
            }
            collections.rows.push(vec![Field::Integer(10), text(smart), text("Every tag"), Field::Null]);
            let each = r#"{criteria="collection",operation="all",value="t"},"#;
            let content = format!(r#"s={{{}combine="intersect"}}"#, each.repeat(78));
            t.push(Table {
                name: "AgLibraryCollectionContent",
                columns: "id_local INTEGER PRIMARY KEY, collection, content, owningModule",
                rows: vec![vec![Field::Integer(1), Field::Integer(10), text(&content), text("ag.library.smart_collection")]],
            });
        });
        let mut s = crate::Session::new().with_fs();
        let report = crate::lightroom_catalog::import(&mut s, &lr, false).unwrap();
        let album = s.catalog.albums().find(|a| a.name == "Every tag").unwrap();
        assert!(!album.is_smart());
        let warnings = report["warnings"].to_string();
        assert!(warnings.contains("Every tag: its rules come to more than 5000 conditions"), "{warnings}");
    }

    /// What the importer makes of a rule set, as one line: its rules as JSON, or `static: <reason>`.
    fn rendered(lua: &str, collections: &[(&str, AlbumId)]) -> String {
        match smart_rules(lua, collections) {
            Ok(set) => serde_json::to_string(&set).unwrap_or_default(),
            Err(why) => format!("static: {why}"),
        }
    }

    /// Every smart collection of the two Lightroom-made test catalogs (109 in the inventory, 134 in the
    /// combinations; no name in both): its stored rules, and the rule they import to or why they stay
    /// static. A criterion, operator or value the rows don't cover can't be in the catalogs. Rows are
    /// `name TAB rules TAB expected`; set `LCC_BLESS_SMART_ROWS=<path>` to write a file with the
    /// expected column filled from the importer, then review it row by row before copying it in.
    #[test]
    fn every_smart_collection_of_the_test_catalogs_imports_as_its_row_says() {
        let collections = [("Holiday", AlbumId(1)), ("Holiday Photos", AlbumId(2))];
        let rows: Vec<Vec<&str>> = include_str!("lightroom_smart_rows.tsv").lines().map(|l| l.split('\t').collect()).collect();
        assert_eq!(rows.len(), 243, "109 + 134 smart collections");
        let mut names: Vec<&str> = rows.iter().map(|r| r[0]).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 243, "no name twice");
        if let Ok(path) = std::env::var("LCC_BLESS_SMART_ROWS") {
            let out: String = rows.iter().map(|r| format!("{}\t{}\t{}\n", r[0], r[1], rendered(r[1], &collections))).collect();
            std::fs::write(path, out).unwrap();
            return;
        }
        // the collections a `collection` rule names aren't in this empty catalog, so that one problem is expected
        let cat = lcc_catalog::Catalog::default();
        for r in &rows {
            assert_eq!(r.len(), 3, "{}: name, rules, expected", r[0]);
            assert_eq!(rendered(r[1], &collections), r[2], "{}", r[0]);
            if let Ok(set) = smart_rules(r[1], &collections) {
                let problems = set.check(&cat);
                assert!(
                    problems.iter().all(|p| p.issue == lcc_catalog::rules::Issue::NoSuchAlbum),
                    "{}: must pass Cf's own check: {problems:?}",
                    r[0]
                );
            }
        }
    }
}
