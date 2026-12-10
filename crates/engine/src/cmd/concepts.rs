//! `concepts.*`: remembered objects. Select a thing on a photo (any mask: an Object click, a
//! brush, People ▸ Clothes…) and name it ("Wedding dress"); `concepts.find` then selects it on
//! other photos. Learning and finding run on SAM 2.1 (open model) on the AI worker; what is
//! learned stays in the library (`concepts.json`).
//!
//! Ported from OneSlips' fork (own design there).

use serde_json::{Value, json};

use super::curves::mask_param;
use super::{CommandSpec, always, bad, cmd};
use crate::Result;

/// The name in `key`: a string, trimmed, 1..=[`crate::concepts_store::MAX_NAME`] characters.
fn name_param(p: &Value, key: &str, c: &str) -> Result<String> {
    let n = match p.get(key) {
        None | Some(Value::Null) => return Err(bad(c, format!("missing `{key}`"))),
        Some(Value::String(n)) => n,
        Some(v) => return Err(bad(c, format!("`{key}` must be text, got {v}"))),
    };
    match crate::concepts_store::clean_name(n) {
        Ok(n) => Ok(n.to_string()),
        Err(_) if n.trim().is_empty() => Err(bad(c, format!("missing `{key}`"))),
        Err(_) => Err(bad(c, format!("`{key}` is too long (at most {} characters)", crate::concepts_store::MAX_NAME))),
    }
}

/// `op`: add (the default), subtract or intersect; anything else, a non-string too, is an error.
fn op_param<'a>(p: &'a Value, c: &str) -> Result<&'a str> {
    match p.get("op") {
        None | Some(Value::Null) => Ok("add"),
        Some(Value::String(op)) if matches!(op.as_str(), "add" | "subtract" | "intersect") => Ok(op),
        Some(v) => Err(bad(c, format!("unknown op {v} (add|subtract|intersect)"))),
    }
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "concepts.list", "Remembered Objects", [], None, "→ {concepts: [{name, examples, photos}]}", always, |s, _| {
            // a file that can't be read is an error, not an empty list
            let store = s.concept_store_checked().map_err(|e| bad("concepts.list", e))?;
            let list: Vec<Value> = store.concepts.iter().map(|c| json!({"name": c.name, "examples": c.examples.len(), "photos": c.photos})).collect();
            Ok(json!({"concepts": list}))
        }),
        cmd!(
            "concepts.teach",
            "Remember as…",
            [],
            None,
            "{name: \"Wedding dress\", id?: photo, mask?: maskId (the selected mask)}: learn what the mask selects (SAM 2.1), adding an example to the remembered object (made when new); teach it on a few photos (worn and hanging, light and dark) → {name, examples} (the app: {pending: true}, a notice follows)",
            always,
            |s, p| {
                let c = "concepts.teach";
                let name = name_param(p, "name", c)?;
                let id = s.photo_or_active(p, c)?;
                let d = s.develop_of(id).ok_or_else(|| bad(c, "no such photo"))?;
                let mid = mask_param(p, c)?.or(s.active_mask).ok_or_else(|| bad(c, "select the mask to learn from (give `mask`)"))?;
                let mask = d.masks.iter().find(|m| m.id == mid).cloned().ok_or_else(|| bad(c, format!("no mask {mid}")))?;
                if mask.components.is_empty() {
                    return Err(bad(c, "the mask selects nothing"));
                }
                match s.concept_teach(id, mask, &name).map_err(|e| bad(c, e))? {
                    Some(n) => Ok(json!({"name": name, "examples": n})),
                    None => Ok(json!({"pending": true, "name": name})),
                }
            }
        ),
        cmd!(
            "concepts.find",
            "Find Remembered Object",
            [],
            None,
            "{name, id?: photo (the active one), mask?: maskId (add to it as a component), op?: add|subtract|intersect (default add)}: select a remembered object on the photo (SAM 2.1): an Object selection named after it, grown from the clicks its look picked → the new mask (the app: {pending: true})",
            always,
            |s, p| {
                let c = "concepts.find";
                let name = name_param(p, "name", c)?;
                // what can be checked up front is, before the selection moves: the parameters, the photo, the object
                // (its name and its file) and the model. What the finding itself runs into after that (the object
                // isn't on the photo, a worker error) is the run's own and leaves the selection on the photo.
                let id = s.photo_or_active(p, c)?;
                let mask = mask_param(p, c)?;
                let op = op_param(p, c)?;
                if s.catalog.photo(id).is_none() {
                    return Err(bad(c, "no such photo"));
                }
                s.concept_find_ready(&name).map_err(|e| bad(c, e))?;
                if s.active() != Some(id) {
                    s.execute("library.select", &json!({"ids": [id.0]}))?;
                }
                match s.concept_find(id, &name, mask, op).map_err(|e| bad(c, e))? {
                    Some(r) => Ok(r),
                    None => Ok(json!({"pending": true, "name": name})),
                }
            }
        ),
        cmd!("concepts.rename", "Rename Remembered Object", [], None, "{from, to}", always, |s, p| {
            let c = "concepts.rename";
            let (from, to) = (name_param(p, "from", c)?, name_param(p, "to", c)?);
            s.with_concepts(|st| st.rename(&from, &to)).map_err(|e| bad(c, e))?.map_err(|e| bad(c, e))?;
            Ok(json!({"name": to}))
        }),
        cmd!("concepts.forget", "Forget Remembered Object", [], None, "{name} → {forgotten}", always, |s, p| {
            let c = "concepts.forget";
            let name = name_param(p, "name", c)?;
            let f = s.with_concepts(|st| st.forget(&name)).map_err(|e| bad(c, e))?;
            Ok(json!({"forgotten": f}))
        }),
    ]
}
