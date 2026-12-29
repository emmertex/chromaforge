//! `library.facets`: the distinct values of metadata fields among the photos in view, with how many photos have
//! each (issue #218: the first piece of Lightroom Classic's Metadata filter columns, and of a table view's column
//! filters). Each field is counted with its own constraint left out of the filter, so a field already narrowed to
//! one value still lists the others it could take; the other fields' constraints and the source apply.

use std::collections::HashMap;

use lcc_catalog::facets::{flag_name, kind_name};
use lcc_catalog::{ColorLabel, FacetPick, Filter, Flag, MediaKind, Photo, RatingOp, Sort};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd};
use crate::{Result, Session};

/// The fields `library.facets` counts (and `library.facetPick` narrows the view by).
pub fn fields() -> Vec<&'static str> {
    lcc_catalog::facets::all_fields().collect()
}
/// Values one field returns without a `limit`.
pub const LIMIT_DEFAULT: usize = 200;
/// Most values one field returns.
pub const LIMIT_MAX: usize = 2000;

/// `f` without the constraint of `field` (the ones the filter bar and sidebar set for it).
fn without(field: &str, f: &Filter) -> Filter {
    let mut f = f.clone();
    match field {
        "camera" => {
            f.camera = None;
            f.cameras.clear();
        }
        "lens" => {
            f.lens = None;
            f.lenses.clear();
        }
        "keyword" => {
            f.keyword = None;
            f.keywords.clear();
        }
        "person" => {
            f.person = None;
            f.people.clear();
        }
        "label" => {
            f.label = None;
            f.labels.clear();
        }
        "flag" => {
            f.flag = None;
            f.flags.clear();
        }
        "rating" => {
            f.rating = 0;
            f.rating_op = Default::default();
        }
        "kind" => (f.kind, f.merged) = (None, None),
        "year" => {
            f.date = None;
            f.date_from = None;
            f.date_to = None;
            f.capture_month_day = None;
            f.capture_before_year = None;
        }
        // the fields picked through `Filter::facets` only; the search text (`iso:>800`) stays
        _ => {}
    }
    f.facets.retain(|p| p.field != field);
    f
}

/// The filter's column pick on `field` in [`Filter::facets`], if any.
fn facet<'a>(f: &'a Filter, field: &str) -> Option<&'a FacetPick> {
    f.facets.iter().find(|p| p.field == field)
}

/// Whether the filter lets photos without a value for `field` through, as a column's "no value" row picks.
pub fn none_chosen(s: &Session, field: &str) -> bool {
    facet(&s.filter, field).is_some_and(|p| p.none)
}

/// The values of `field` the filter has chosen, spelled as `library.facets` lists them.
pub fn chosen(s: &Session, field: &str) -> Vec<String> {
    let f = &s.filter;
    let list = |one: &Option<String>, many: &[String]| {
        let mut out: Vec<String> = Vec::new();
        for v in one.iter().chain(many.iter()) {
            if !out.iter().any(|o| o.eq_ignore_ascii_case(v)) {
                out.push(v.clone());
            }
        }
        out
    };
    // a column whose no-value row is picked keeps its values in `Filter::facets`
    let mut out = match field {
        "camera" => list(&f.camera, &f.cameras),
        "lens" => list(&f.lens, &f.lenses),
        "keyword" => list(&f.keyword, &f.keywords),
        "person" => list(&f.person, &f.people),
        "label" => {
            let mut v: Vec<ColorLabel> = f.labels.clone();
            v.extend(f.label.filter(|l| !f.labels.contains(l)));
            v.into_iter().map(|l| s.catalog.label_name(l)).collect()
        }
        "flag" => f.flag.into_iter().chain(f.flags.iter().copied()).map(flag_name).map(str::to_string).fold(Vec::new(), |mut v, n| {
            if !v.contains(&n) {
                v.push(n);
            }
            v
        }),
        "rating" if f.rating_op == RatingOp::Exactly && f.rating > 0 => vec![f.rating.to_string()],
        "kind" => f.kind.map(kind_name).map(str::to_string).into_iter().chain(f.merged.clone()).collect(),
        "rating" if f.rating_op == RatingOp::Exactly && f.rating == 0 => vec!["0".to_string()],
        "year" => f.date.iter().filter(|d| lcc_catalog::dates::valid_date_prefix(d)).cloned().collect(),
        _ => facet(f, field).map(|p| p.values.clone()).unwrap_or_default(),
    };
    if let Some(pk) = facet(f, field) {
        for value in &pk.values {
            if !out.iter().any(|o| o.eq_ignore_ascii_case(value)) {
                out.push(value.clone());
            }
        }
    }
    out
}

/// `library.facetPick`: a click on a Metadata column's value. `values` with a `mode` sets the choice: `replace`
/// chooses exactly those values, `toggle` adds each one or removes it when it is chosen (⌘-click); a ⇧-click's run
/// is the explicit list the caller worked out. Any of the chosen values matches. The older `value` form toggles a
/// value of the fields that take several (camera, lens, keyword, person, label and the facet fields) and sets or
/// clears the one value of flag, rating, kind and year; no value clears the field. `none: true` toggles the photos
/// without a value instead (the column's "no value" row), which combine with the chosen values (any matches).
fn pick(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.facetPick";
    let Some(field) = p.get("field").and_then(Value::as_str).filter(|f| lcc_catalog::facets::is_field(f)) else {
        return Err(bad(C, format!("field is one of {}", fields().join(", "))));
    };
    let none_arg = match p.get("none") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(bad(C, "none is true or false")),
    };
    let done = |s: &mut Session| Ok(json!({"field": field, "chosen": chosen(s, field), "none": none_chosen(s, field), "count": s.visible().len()}));
    if let Some(list) = p.get("values") {
        let Some(list) = list.as_array() else { return Err(bad(C, "values is a list of strings")) };
        let mut given = Vec::new();
        for v in list {
            given.push(v.as_str().ok_or_else(|| bad(C, "values is a list of strings"))?.to_string());
        }
        let (before, none_before) = (chosen(s, field), none_chosen(s, field));
        let (next, none) = match p.get("mode").and_then(Value::as_str) {
            Some("replace") => (given, none_arg.unwrap_or(false)),
            Some("toggle") => {
                let mut next = before;
                for v in given {
                    match next.iter().position(|b| b.eq_ignore_ascii_case(&v)) {
                        Some(i) => {
                            next.remove(i);
                        }
                        None => next.push(v),
                    }
                }
                (next, if none_arg == Some(true) { !none_before } else { none_before })
            }
            _ => return Err(bad(C, "mode is replace or toggle")),
        };
        set_choice(s, field, next, none)?;
        return done(s);
    }
    if none_arg == Some(true) {
        let (before, none_before) = (chosen(s, field), none_chosen(s, field));
        set_choice(s, field, before, !none_before)?;
        return done(s);
    }
    let value = match p.get("value") {
        None | Some(Value::Null) => None,
        Some(Value::String(v)) if !v.trim().is_empty() => Some(v.trim().to_string()),
        Some(_) => return Err(bad(C, "value is a non-empty string (or null to clear the field)")),
    };
    let Some(value) = value else {
        set_choice(s, field, Vec::new(), false)?;
        return done(s);
    };
    let before = chosen(s, field);
    let on = before.iter().any(|b| b.eq_ignore_ascii_case(&value));
    let (next, none) = if matches!(field, "flag" | "rating" | "kind" | "year") {
        // one value: a second click clears it
        (if on { Vec::new() } else { vec![value] }, false)
    } else if on {
        (before.into_iter().filter(|b| !b.eq_ignore_ascii_case(&value)).collect(), none_chosen(s, field))
    } else {
        (before.into_iter().chain([value]).collect(), none_chosen(s, field))
    };
    set_choice(s, field, next, none)?;
    done(s)
}

/// Writes the choice on `field`: no value and no `none` clears it; one value goes in the dedicated field (`flag`,
/// `rating` exactly, `kind` or `merged`, `date`, the single list of camera, lens…), as the filter bar's other
/// controls read it; several go in `Filter::flags` (flag) or a `Filter::facets` entry (rating, kind, year, the facet
/// fields), with every other form cleared: the dedicated field would AND with the list. A camera, lens, keyword,
/// person or label pick with the no-value row keeps its values in the `Filter::facets` entry (the union).
fn set_choice(s: &mut Session, field: &str, values: Vec<String>, none: bool) -> Result<()> {
    const C: &str = "library.facetPick";
    let mut vals: Vec<String> = Vec::new();
    for v in values {
        let v = v.trim().to_string();
        if !v.is_empty() && !vals.iter().any(|o| o.eq_ignore_ascii_case(&v)) {
            vals.push(v);
        }
    }
    if none && matches!(field, "flag" | "rating" | "kind" | "faces") {
        return Err(bad(C, format!("every photo has a {field}: pick its value (flag none, rating 0, faces 0) instead")));
    }
    let put = |f: &mut Filter, field: &str, values: Vec<String>, none: bool| {
        f.facets.retain(|p| p.field != field);
        let pk = FacetPick { field: field.to_string(), values, none };
        if !pk.is_empty() {
            f.facets.push(pk);
        }
    };
    match field {
        "camera" | "lens" | "keyword" | "person" | "label" => {
            let mut labels = Vec::new();
            if field == "label" {
                for name in &vals {
                    let Some(l) = ColorLabel::ALL.into_iter().find(|l| s.catalog.label_name(*l).eq_ignore_ascii_case(name)) else {
                        return Err(bad(C, format!("no colour label is named `{name}`")));
                    };
                    labels.push(l);
                }
                labels.sort();
                labels.dedup();
            }
            let f = &mut s.filter;
            match field {
                "camera" => (f.camera, f.cameras) = (None, Vec::new()),
                "lens" => (f.lens, f.lenses) = (None, Vec::new()),
                "keyword" => (f.keyword, f.keywords) = (None, Vec::new()),
                "person" => (f.person, f.people) = (None, Vec::new()),
                _ => (f.label, f.labels) = (None, Vec::new()),
            }
            if none {
                put(f, field, vals, true);
            } else {
                put(f, field, Vec::new(), false);
                match field {
                    "camera" => f.cameras = vals,
                    "lens" => f.lenses = vals,
                    "keyword" => f.keywords = vals,
                    "person" => f.people = vals,
                    _ => f.labels = labels,
                }
            }
        }
        "flag" => {
            let mut flags = Vec::new();
            for v in &vals {
                flags.push(match v.to_ascii_lowercase().as_str() {
                    "pick" => Flag::Pick,
                    "reject" => Flag::Reject,
                    "none" => Flag::None,
                    other => return Err(bad(C, format!("flag `{other}` is pick, reject or none"))),
                });
            }
            // the filmstrip's order: Picked, Unflagged, Rejected
            flags.sort_by_key(|f| match f {
                Flag::Pick => 0,
                Flag::None => 1,
                Flag::Reject => 2,
            });
            let f = &mut s.filter;
            (f.flag, f.flags) = if flags.len() == 1 { (flags.first().copied(), Vec::new()) } else { (None, flags) };
        }
        "rating" => {
            let mut ratings = Vec::new();
            for v in &vals {
                // 0: exactly unrated
                ratings.push(v.parse::<u8>().ok().filter(|r| *r <= 5).ok_or_else(|| bad(C, format!("rating `{v}` is 0 (unrated) to 5")))?);
            }
            ratings.sort_unstable();
            let f = &mut s.filter;
            f.facets.retain(|p| p.field != "rating");
            match ratings.as_slice() {
                [] => (f.rating, f.rating_op) = (0, RatingOp::AtLeast),
                [r] => (f.rating, f.rating_op) = (*r, RatingOp::Exactly),
                _ => {
                    (f.rating, f.rating_op) = (0, RatingOp::AtLeast);
                    put(f, "rating", ratings.iter().map(u8::to_string).collect(), false);
                }
            }
        }
        "kind" => {
            let mut kinds = Vec::new();
            for v in &vals {
                let known = ["image", "raw", "video", "hdr", "panorama", "hdrPanorama", "focusStack"];
                let Some(k) = known.into_iter().find(|k| k.eq_ignore_ascii_case(v)) else {
                    return Err(bad(C, format!("kind `{v}` is image, raw, video, hdr, panorama, hdrPanorama or focusStack")));
                };
                kinds.push(k.to_string());
            }
            let f = &mut s.filter;
            (f.kind, f.merged) = (None, None);
            f.facets.retain(|p| p.field != "kind");
            match kinds.as_slice() {
                [] => {}
                [k] => match k.as_str() {
                    "image" => f.kind = Some(MediaKind::Image),
                    "raw" => f.kind = Some(MediaKind::Raw),
                    "video" => f.kind = Some(MediaKind::Video),
                    merged => f.merged = Some(merged.to_string()),
                },
                _ => put(f, "kind", kinds, false),
            }
        }
        "year" => {
            if let Some(bad_date) = vals.iter().find(|y| !lcc_catalog::dates::valid_date_prefix(y)) {
                return Err(bad(C, format!("date `{bad_date}` is YYYY, YYYY-MM or YYYY-MM-DD")));
            }
            vals.sort();
            let f = &mut s.filter;
            f.date = None;
            (f.date_from, f.date_to) = (None, None);
            f.facets.retain(|p| p.field != "year");
            if none || vals.len() > 1 {
                put(f, "year", vals, none);
            } else {
                f.date = vals.pop();
            }
        }
        // the fields picked through `Filter::facets`: several values, any of which matches
        _ => put(&mut s.filter, field, vals, none),
    }
    Ok(())
}

/// The values `field` takes for photo `p` (several for keywords and people; none when it has no value).
fn values(s: &Session, field: &str, p: &Photo) -> Vec<String> {
    lcc_catalog::facets::values(p, &s.catalog, field)
}

/// Numeric fields sort by value; the rest by count, most first, then by name.
fn numeric(field: &str) -> bool {
    lcc_catalog::facets::is_numeric(field)
}

fn facets(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.facets";
    // the `missing` filter and Missing File rules read the catalog's list of gone files
    s.sync_missing_files();
    let fields: Vec<String> = match p.get("fields") {
        None | Some(Value::Null) => fields().into_iter().map(str::to_string).collect(),
        Some(Value::Array(a)) => {
            let mut out = Vec::new();
            for v in a {
                let Some(name) = v.as_str().filter(|n| lcc_catalog::facets::is_field(n)) else {
                    return Err(bad(C, format!("fields are among {}", fields().join(", "))));
                };
                if !out.iter().any(|o| o == name) {
                    out.push(name.to_string());
                }
            }
            out
        }
        Some(_) => return Err(bad(C, "fields must be a list of field names")),
    };
    let limit = match p.get("limit") {
        None | Some(Value::Null) => LIMIT_DEFAULT,
        Some(v) => {
            v.as_u64().map(|n| usize::try_from(n).unwrap_or(usize::MAX).min(LIMIT_MAX)).ok_or_else(|| bad(C, "limit must be a whole number"))?
        }
    };
    let mut out = serde_json::Map::new();
    for field in &fields {
        let f = s.shown_filter(&without(field, &s.filter));
        let ids = s.catalog.query(&f, &Sort::default());
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut none = 0usize;
        for photo in ids.iter().filter_map(|id| s.catalog.photo(*id)) {
            let mut vals = values(s, field, photo);
            vals.sort();
            vals.dedup();
            if vals.is_empty() {
                none += 1;
            }
            for v in vals {
                *counts.entry(v).or_default() += 1;
            }
        }
        let distinct = counts.len();
        let mut rows: Vec<(String, usize)> = counts.into_iter().collect();
        if numeric(field) {
            rows.sort_by(|a, b| {
                let key = |v: &str| lcc_catalog::facets::sort_key(field, v).unwrap_or(f64::MAX);
                key(&a.0).total_cmp(&key(&b.0)).then_with(|| a.0.cmp(&b.0))
            });
        } else {
            rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| lcc_catalog::names::name_order(&a.0, &b.0)));
        }
        let shown: Vec<Value> = rows.into_iter().take(limit).map(|(value, count)| json!({"value": value, "count": count})).collect();
        let mut entry = json!({"photos": ids.len(), "none": none, "distinct": distinct, "values": shown, "chosen": chosen(s, field), "noneChosen": none_chosen(s, field)});
        if field == "year" {
            let tree: Vec<Value> = lcc_catalog::date_groups_from(ids.iter().filter_map(|id| s.catalog.photo(*id).map(|p| &**p)))
                .into_iter()
                .map(|g| {
                    let months: Vec<Value> = g
                        .months
                        .into_iter()
                        .map(|(month, count)| {
                            let days: Vec<Value> = g
                                .days
                                .iter()
                                .filter(|(day, _)| day.starts_with(month.as_str()))
                                .map(|(day, count)| json!({"day": day, "count": count}))
                                .collect();
                            json!({"month": month, "count": count, "days": days})
                        })
                        .collect();
                    json!({"year": g.year, "count": g.count, "months": months})
                })
                .collect();
            entry["tree"] = Value::Array(tree);
        }
        out.insert(field.clone(), entry);
    }
    Ok(Value::Object(out))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "library.facetPick",
            "Pick Metadata Value",
            [],
            None,
            "{field: a library.facets field, values?: [values as library.facets lists them], mode?: \"replace\" (choose exactly these) | \"toggle\" (add each, or remove it when chosen), value?: a value as library.facets lists it (null: clear the field), none?: true (toggle the photos without a value)} → {field, chosen, none, count}: a Metadata filter column's click: flag, rating (exactly; 0 = unrated), kind and year (YYYY, YYYY-MM or YYYY-MM-DD) take the one value, and a second click clears it; the other fields toggle the value among the chosen ones (any matches). `none` adds or removes the photos without a value (no camera, keyword, label, capture date, title…), which any chosen value also lets through",
            always,
            pick
        ),
        cmd!(
        query "library.facets",
        "Metadata Facets",
        [],
        None,
        "{fields?: [camera | lens | keyword | person | faces | label | flag | rating | kind | year | iso | focal | format | title | headline | caption | creator | copyright | location | city | country | aspect | preset | ai] (default: all), limit? (values per field, default 200, at most 2000)} → {<field>: {photos, none, distinct, values: [{value, count}], tree? (year only: [{year, count, months: [{month, count, days: [{day, count}]}]}]), chosen: [the values the filter picked], noneChosen}}. format: the file format (JPG, CR3, TIFF…); aspect: the developed aspect ratio (3:2, 4:5, 16:9…); preset: develop presets applied (from History); ai: AI tools in use (Denoise, Subject mask…); faces: how many face regions a photo has (0 when none). The values each field takes among the photos in view (the source, and the filter without that field's own constraint), with how many photos have each; `none`: photos without one. Counts by most photos first; rating, year, ISO, focal length and face count by value",
            always,
            facets
        ),
    ]
}
