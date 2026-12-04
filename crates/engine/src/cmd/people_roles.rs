//! `people.*` roles: who has a role in a shoot ("Bride" is Sam in this folder), so masks and
//! presets that say "the Bride" find that person on each photo. Kept in the library's
//! `people.json` ([`crate::people_store`]), never in sidecars, exports or on the network;
//! `people.forget` / `people.forgetAll` delete it.
//!
//! Ported from OneSlips' fork (own design there).

use lcc_catalog::PhotoId;
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd, str_param};
use crate::people_store::Scope;
use crate::{Result, Session};

fn always(_: &Session) -> std::result::Result<(), String> {
    Ok(())
}

fn name_param(p: &Value, key: &str, c: &str) -> Result<String> {
    let n = str_param(p, key).map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(c, format!("missing `{key}`")))?;
    if n.chars().count() > 200 {
        return Err(bad(c, format!("`{key}` is too long")));
    }
    Ok(n.to_string())
}

fn scope_param(s: &Session, p: &Value, photo: Option<PhotoId>, c: &str) -> Result<Scope> {
    let v = p.get("scope").cloned().unwrap_or(Value::Null);
    let folder_of = |id: PhotoId| s.photo_context(id).folder;
    Ok(match &v {
        Value::Null => Scope::Folder(photo.and_then(folder_of).ok_or_else(|| bad(c, "the photo has no folder: give `scope`"))?),
        Value::String(k) if matches!(k.as_str(), "folder" | "current") => {
            Scope::Folder(photo.and_then(folder_of).ok_or_else(|| bad(c, "the photo has no folder: give `scope`"))?)
        }
        Value::Object(o) => {
            if let Some(f) = o.get("folder").and_then(Value::as_str) {
                Scope::Folder(crate::people_store::norm_folder(f))
            } else if let Some(a) = o.get("album").and_then(Value::as_u64) {
                Scope::Album(a)
            } else if let (Some(f), Some(t)) = (o.get("from").and_then(Value::as_str), o.get("to").and_then(Value::as_str)) {
                let d = |x: &str| x.get(..10).unwrap_or(x).to_string();
                Scope::Dates { from: d(f), to: d(t) }
            } else if let Some(ids) = o.get("ids").and_then(Value::as_array) {
                Scope::Photos(ids.iter().filter_map(Value::as_u64).take(100_000).collect())
            } else {
                return Err(bad(c, "`scope` must be \"folder\", {folder}, {album}, {from, to} or {ids}"));
            }
        }
        _ => return Err(bad(c, "`scope` must be \"folder\", {folder}, {album}, {from, to} or {ids}")),
    })
}

fn scope_json(sc: &Scope) -> Value {
    serde_json::to_value(sc).unwrap_or(Value::Null)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "masks.recompute",
            "Recompute AI Masks",
            [],
            None,
            "{id? | ids?: [photoId], force?: bool (false: only what is missing)}: complete each photo's mask recipes: People by name or role, gradients anchored to the people, Object and Describe selections (the segmenter: waited for in the CLI / MCP; in the app queued on the AI worker as one activity row, `aiMasks`, and `queued` says how many) → {photos: [{id, changed, notes, queued?}]}",
            always,
            |s, p| {
                let c = "masks.recompute";
                let ids: Vec<PhotoId> = match p.get("ids") {
                    Some(Value::Array(a)) => {
                        a.iter().map(|v| v.as_u64().map(PhotoId).ok_or_else(|| bad(c, "`ids` are photo ids"))).collect::<Result<_>>()?
                    }
                    Some(_) => return Err(bad(c, "`ids` are photo ids")),
                    None => {
                        vec![p.get("id").and_then(Value::as_u64).map(PhotoId).or_else(|| s.active()).ok_or_else(|| bad(c, "no photo (give `id`)"))?]
                    }
                };
                let force = super::bool_or(p, "force", false);
                let mut photos = Vec::new();
                for id in ids.into_iter().take(10_000) {
                    if s.catalog.photo(id).is_none() {
                        return Err(bad(c, format!("no photo {}", id.0)));
                    }
                    if s.segmenter.background {
                        // the app: never waits for the model
                        let (done, queued) = s.compute_masks_later(id, force)?;
                        photos.push(json!({"id": id.0, "changed": done.changed, "notes": done.notes, "queued": queued}));
                        continue;
                    }
                    let done = s.compute_masks(id, force)?;
                    photos.push(json!({"id": id.0, "changed": done.changed, "notes": done.notes}));
                }
                Ok(json!({"photos": photos}))
            }
        ),
        cmd!(
            "mask.updateAi",
            "Update AI Mask",
            [],
            None,
            "{id?: maskId (default: the selected mask), photo?: photoId}: compute the mask's AI selections again from this photo, replacing what it holds (copied, synced or stale); an Object needs its clicks on this photo. In the app on the AI worker (activity row `aiMasks`) → {changed, notes, queued?}",
            super::has_active,
            |s, p| {
                let c = "mask.updateAi";
                let photo = p.get("photo").and_then(Value::as_u64).map(PhotoId).or_else(|| s.active()).ok_or_else(|| bad(c, "no photo"))?;
                let mask = match p.get("id") {
                    Some(v) => Some(v.as_u64().and_then(|v| u32::try_from(v).ok()).ok_or_else(|| bad(c, "`id` is a mask id"))?),
                    None => Some(s.active_mask.ok_or_else(|| bad(c, "no mask selected (give `id`)"))?),
                };
                let (done, queued) = s.update_ai_mask(photo, mask)?;
                Ok(json!({"changed": done.changed, "notes": done.notes, "queued": queued}))
            }
        ),
        cmd!(
            "masks.updateAi",
            "Update All AI Masks",
            ["Photo", "Develop Settings"],
            None,
            "{ids?: [photoId] (default: the selection)}: every AI mask on the photos computed again from each photo's own pixels (as `mask.updateAi` on each); in the app one activity row for the batch → {photos: [{id, changed, notes, queued?}]}",
            super::has_selection,
            |s, p| {
                let c = "masks.updateAi";
                let ids = s.targets(p)?;
                if ids.len() > 50_000 {
                    return Err(bad(c, "at most 50000 photos at a time"));
                }
                let mut photos = Vec::new();
                for id in ids {
                    let (done, queued) = s.update_ai_mask(id, None)?;
                    photos.push(json!({"id": id.0, "changed": done.changed, "notes": done.notes, "queued": queued}));
                }
                Ok(json!({"photos": photos}))
            }
        ),
        cmd!(
            "people.setRole",
            "Set Role",
            [],
            None,
            "{role: \"Bride\", person: \"Sam\", id?, scope?: \"folder\" (the photo's folder, default) | {folder} | {album} | {from, to} (dates) | {ids}}: who has the role in this shoot; masks and presets saying \"Bride\" find that person → {role, person, scope}",
            always,
            |s, p| {
                let c = "people.setRole";
                let (role, person) = (name_param(p, "role", c)?, name_param(p, "person", c)?);
                let photo = p.get("id").and_then(Value::as_u64).map(PhotoId).or_else(|| s.active());
                let scope = scope_param(s, p, photo, c)?;
                let sj = scope_json(&scope);
                s.with_people(|st| st.set_role(&role, &person, scope)).map_err(crate::EngineError::Other)?.map_err(|e| bad(c, e))?;
                Ok(json!({"role": role, "person": person, "scope": sj}))
            }
        ),
        cmd!(
            query "people.roles",
            "Roles",
            [],
            None,
            "{id?} → {here: [{role, person}] (for the photo), roles: [{role, person, scope}] (all)}",
            always,
            |s, p| {
                let photo = p.get("id").and_then(Value::as_u64).map(PhotoId).or_else(|| s.active());
                let ctx = photo.map(|id| s.photo_context(id));
                let store = s.people_store().clone();
                let here: Vec<Value> =
                    ctx.map(|c| store.roles_for(&c).into_iter().map(|(r, n)| json!({"role": r, "person": n})).collect()).unwrap_or_default();
                let all: Vec<Value> =
                    store.roles.iter().map(|b| json!({"role": b.role, "person": b.person, "scope": scope_json(&b.scope)})).collect();
                Ok(json!({"here": here, "roles": all}))
            }
        ),
        cmd!("people.clearRole", "Clear Role", [], None, "{role, scope?: as people.setRole (omitted: everywhere)} → {removed}", always, |s, p| {
            let c = "people.clearRole";
            let role = name_param(p, "role", c)?;
            let scope = if p.get("scope").is_some() { Some(scope_param(s, p, s.active(), c)?) } else { None };
            let n = s.with_people(|st| st.clear_role(&role, scope.as_ref())).map_err(crate::EngineError::Other)?;
            Ok(json!({"removed": n}))
        }),
        cmd!(
            "people.forget",
            "Forget This Person",
            [],
            None,
            "{person}: delete the roles and appearance examples kept for them in people.json (biometric data; their name on the photos stays) → {forgotten}",
            always,
            |s, p| {
                let person = name_param(p, "person", "people.forget")?;
                let forgotten = s.with_people(|st| st.forget(&person)).map_err(crate::EngineError::Other)?;
                Ok(json!({"forgotten": forgotten}))
            }
        ),
        cmd!(
            "people.learn",
            "Learn People's Looks",
            [],
            None,
            "{ids?}: remember how the people named on the photos (their named Face regions) look (clothes, hair, face proportions; MediaPipe faces, SAM 2.1 when installed), so People masks by name find them on photos where nobody named them; kept in people.json → {learned, pending, stopped} (the app: computed in the background). Several photos get a row whose ✕ stops it between photos (`stopped`); what was learned stays",
            super::has_selection,
            |s, p| {
                let c = "people.learn";
                let ids = s.targets(p)?;
                if ids.len() > 10_000 {
                    return Err(bad(c, "at most 10000 photos at a time"));
                }
                // the row's ✕ (from an agent's other connection) stops it between photos; each
                // photo's looks are kept whole
                let task = (ids.len() > 1).then(|| s.activity.start("people", "Learning people's looks", crate::activity::Cancel::Yes));
                let total = ids.len() as u64;
                let (mut learned, mut pending, mut stopped) = (0, 0, false);
                for (k, id) in ids.into_iter().enumerate() {
                    if task.as_ref().is_some_and(crate::activity::TaskGuard::is_cancelled) {
                        stopped = true;
                        break;
                    }
                    #[cfg(test)]
                    std::thread::sleep(std::time::Duration::from_millis(crate::identity::LEARN_STEP_MS.load(std::sync::atomic::Ordering::Relaxed)));
                    match s.photo_appearance(id, true).map_err(|e| bad(c, e))? {
                        Some(faces) => learned += s.learn_named_faces(id, &faces).map_err(|e| bad(c, e))?,
                        None => pending += 1,
                    }
                    if let Some(t) = &task {
                        t.progress(k as u64 + 1, total);
                    }
                }
                drop(task);
                Ok(json!({"learned": learned, "pending": pending, "stopped": stopped}))
            }
        ),
        cmd!(
            "people.forgetAll",
            "Forget All Roles and Appearance Data",
            [],
            None,
            "{}: empty people.json: every role and appearance example (names on the photos and face recognition stay; see faces.* for those) → {deleted: [files]}",
            always,
            |s, _| {
                s.with_people(|st| *st = crate::people_store::PeopleStore::default()).map_err(crate::EngineError::Other)?;
                Ok(json!({"deleted": [crate::people_store::FILE]}))
            }
        ),
    ]
}
