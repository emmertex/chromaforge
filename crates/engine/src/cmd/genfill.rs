//! Generative fill commands (`docs/generative-fill.md`): the providers and their terms, the
//! user's own API keys (never echoed), consent, what a generation would send and cost, Generate,
//! and choosing a variation. Plus `spot.fromMask`, which turns a mask (an Object selection made
//! with a click, a brushed mask…) into a Fill or Generate spot.

use lcc_develop::{Spot, SpotMode};
use lcc_geom::Point;
use serde_json::{Value, json};

#[cfg(not(target_arch = "wasm32"))]
use super::f64_or;
use super::{CommandSpec, bad, bool_or, cmd, has_active, str_param};
use crate::{Result, Session};

/// `index` from the params, else the selected spot.
fn spot_index(s: &Session, p: &Value, c: &str) -> Result<usize> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let n = s.develop_of(id).map_or(0, |d| d.spots.len());
    let i = p.get("index").and_then(Value::as_u64).map(|v| v as usize).or(s.active_spot).ok_or_else(|| bad(c, "no spot selected (give `index`)"))?;
    if i >= n {
        return Err(bad(c, "no such spot"));
    }
    Ok(i)
}

#[cfg(not(target_arch = "wasm32"))]
fn provider(p: &Value, c: &str) -> Result<lcc_genfill::cloud::Provider> {
    match str_param(p, "provider") {
        None => Ok(lcc_genfill::cloud::DEFAULT),
        Some(id) => lcc_genfill::cloud::Provider::parse(id).map_err(|e| bad(c, e)),
    }
}

/// `mode` of a generation: `remove` (the default; no text erases, text is an instruction edit inside the selection) or
/// `fill` (Generative Fill: invents what the prompt says inside the selection). Returns whether it is Fill.
#[cfg(not(target_arch = "wasm32"))]
fn fill_param(p: &Value, c: &str) -> Result<bool> {
    match str_param(p, "mode").unwrap_or("remove") {
        "remove" => Ok(false),
        "fill" => Ok(true),
        m => Err(bad(c, format!("mode must be remove or fill, not `{m}`"))),
    }
}

/// The mask's path beside a preview at `path`: both must be new `.png` files, so a preview never replaces a file.
#[cfg(not(target_arch = "wasm32"))]
fn preview_paths(path: &str) -> std::result::Result<std::path::PathBuf, String> {
    let path = std::path::Path::new(path);
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
        return Err("previewPath must be a .png file name".into());
    }
    let mask = path.with_extension("mask.png");
    for p in [path, mask.as_path()] {
        if std::fs::symlink_metadata(p).is_ok() {
            return Err(format!("{} already exists: give a new file name", p.display()));
        }
    }
    Ok(mask)
}

/// Write the preview and its mask as new files; neither is left without the other.
#[cfg(not(target_arch = "wasm32"))]
fn write_previews(path: &std::path::Path, png: &[u8], mask_path: &std::path::Path, mask: &[u8]) -> std::result::Result<(), String> {
    let failed = |p: &std::path::Path, e: std::io::Error| format!("could not write the preview {}: {e}", p.display());
    lcc_catalog::safe_file::write_new_nosync(path, png).map_err(|e| failed(path, e))?;
    lcc_catalog::safe_file::write_new_nosync(mask_path, mask).map_err(|e| {
        let e = failed(mask_path, e);
        match std::fs::remove_file(path) {
            Ok(()) => e,
            Err(left) => format!("{e}; {} is left behind ({left})", path.display()),
        }
    })
}

/// USD rounded up to the cent: a price shown is never under the one computed.
#[cfg(not(target_arch = "wasm32"))]
fn cents(usd: f64) -> f64 {
    // (`+ 0.0`: nothing is `0.0`, not `-0.0`)
    (usd * 100.0 - 1e-6).ceil() / 100.0 + 0.0
}

/// One provider as `genfill.providers` lists it (never the key).
#[cfg(not(target_arch = "wasm32"))]
pub fn provider_json(s: &Session, pr: lcc_genfill::cloud::Provider) -> Value {
    let i = pr.info();
    let per_image = lcc_genfill::cloud::price(pr, lcc_genfill::cloud::Intent::Fill, (1000, 1000), (1000, 1000), 1);
    // why a key that is set up can't be used (never quoting it)
    let problem = s.genfill.keys.get(pr).err();
    let (kind, name) = match &problem {
        Some(lcc_genfill::cloud::keys::KeyProblem::Env { var }) => (Some("env"), Some(var.clone())),
        Some(lcc_genfill::cloud::keys::KeyProblem::Saved) => (Some("saved"), None),
        Some(lcc_genfill::cloud::keys::KeyProblem::File { path, .. }) => (Some("file"), Some(path.display().to_string())),
        None => (None, None),
    };
    json!({
        "id": i.id,
        "name": i.name,
        "default": pr == lcc_genfill::cloud::DEFAULT,
        // This computer needs a complete download and an explicit opt-in.
        "installed":pr.is_local() && s.segmenter.open_model_installed("flux2-klein"),
        "supported":!pr.is_local() || lcc_onnxrt::compiled_in(),
        "local": pr.is_local(),
        "model": if pr.is_local() { json!("flux2-klein") } else { Value::Null },
        "configured": s.genfill.configured(pr),
        "keySource": s.genfill.keys.status(pr).id(),
        "keyHint": s.genfill.keys.hint(pr),
        // null when the key can be used, or none is set up
        "keyProblem": problem.map(|e| e.to_string()),
        "keyProblemKind": kind,
        "keyProblemName": name,
        "keyEnv": lcc_genfill::cloud::keys::env_var(pr),
        "keyUrl": i.key_url,
        "consented": s.genfill.consented(i.id),
        "accepted": s.genfill.accepted(i.id),
        "fillModel": i.fill_model,
        "removeModel": i.remove_model,
        "editModel": i.edit_model,
        "maxSide": i.max_side,
        // for a 1 MP area (null: not known); a plan gives the price of what is really sent
        "usdPerImage": per_image.map(|c| cents(c.usd)),
        "usdPerImageUpTo": per_image.is_some_and(|c| c.upper_bound),
        "pricesChecked": lcc_genfill::cloud::PRICES_CHECKED,
        "policy": {"summary": i.policy.summary, "url": i.policy.url, "trainsByDefault": i.policy.training.known(), "checked": i.policy.checked, "provenance": i.policy.provenance},
        "caveat": i.caveat,
    })
}

/// What generating spot `index` with `pr` would send: the plan for the photo's native size.
#[cfg(not(target_arch = "wasm32"))]
pub fn plan_json(
    s: &Session,
    id: crate::PhotoId,
    index: usize,
    pr: lcc_genfill::cloud::Provider,
    variations: u32,
    intent: lcc_genfill::cloud::Intent,
) -> std::result::Result<(Value, crate::genfill::Plan), String> {
    let p = s.catalog.photo(id).ok_or("no such photo")?;
    let spot = p.develop.spots.get(index).ok_or("no such spot")?;
    let lim = crate::genfill::Limits::for_provider(pr);
    let plan = crate::genfill::plan(spot, &p.develop, crate::media::render_lens(p), p.width as usize, p.height as usize, lim)?;
    // Generate sends every area of the photo that has no fill yet: the totals are a send's own
    let fill = intent == lcc_genfill::cloud::Intent::Fill;
    // (only the intent the prompt and mode make matters to the price)
    let prompt = if intent == lcc_genfill::cloud::Intent::Erase { "" } else { "x" };
    let wanted = crate::genfill_send::Wanted {
        photo: id,
        job: crate::genfill_send::WantedJob::Areas(s.genfill_areas(id, index)),
        provider: pr.info().id.to_string(),
        prompt: prompt.to_string(),
        fill,
        variations,
    };
    let n = wanted.results();
    let totals = s.genfill_estimate(&wanted)?;
    // this area alone
    let alone = lcc_genfill::cloud::price(pr, intent, plan.tile.send, plan.tile.send, n);
    let mut warnings = Vec::new();
    if plan.scale < 0.95 {
        warnings.push(format!(
            "The area is larger than {} sends at full resolution: it is generated at {:.0} % and comes out softer than the rest of the photo.",
            pr.info().name,
            plan.scale * 100.0
        ));
    }
    if totals.left_out > 0 {
        warnings.push(format!(
            "One send takes at most {} requests: {} of the areas are left for another one.",
            crate::genfill::MAX_REQUESTS,
            totals.left_out
        ));
    }
    match s.genfill.endpoint(pr) {
        Ok(at) if at.is_mock() => warnings.push("Goes to the local mock server, not to the service.".to_string()),
        Ok(_) => {}
        Err(e) => warnings.push(e),
    }
    let t = &plan.tile;
    // (sent the way up the person sees the photo)
    let (sw, sh) = if p.develop.orientation.swaps_axes() { (t.send.1, t.send.0) } else { t.send };
    let crop = json!({"x": t.crop[0], "y": t.crop[1], "w": t.crop[2] - t.crop[0], "h": t.crop[3] - t.crop[1], "sentW": sw, "sentH": sh});
    let v = json!({
        "provider": pr.info().id,
        "requests": totals.requests,
        "images": totals.images,
        "areas": totals.areas,
        "leftOut": totals.left_out,
        // this area alone, then the whole send; null: not known
        "usd": alone.map(|c| cents(c.usd)),
        "usdTotal": totals.usd(),
        "upTo": totals.up_to,
        "pricesChecked": lcc_genfill::cloud::PRICES_CHECKED,
        "scale": plan.scale,
        "soft": plan.scale < 0.95,
        "crop": crop,
        "photo": {"w": p.width, "h": p.height},
        "sends": "only this crop, in one request, with the mask of the area to fill, less what retouching hides and the crop leaves out; usually the area around it, but all of the visible photo for a small or tightly cropped photo or a large area, never its metadata",
        "warnings": warnings,
    });
    Ok((v, plan))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "genfill.providers", "Generative Fill Providers", [], None, "{} → {providers: [{id, name, default, local (runs on this computer: no key or cost; configured once model flux2-klein is installed and enabled), model, configured, keySource: none|settings|env, keyHint (last 4 characters), keyProblem (why a key that is set up can't be used), keyProblemKind: null|env|saved|file, keyProblemName, keyEnv, keyUrl, consented (to what is sent as now described), accepted (an acceptance is on record, which can be withdrawn), maxSide, usdPerImage (for a 1 MP area), usdPerImageUpTo, pricesChecked, policy: {summary, url, trainsByDefault (true|false, null where the service does not say), checked, provenance}, caveat}], mock: bool, mockError, running}: never the keys", |_| Ok(()), |s, _| {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let list: Vec<Value> = lcc_genfill::cloud::ALL.iter().map(|p| provider_json(s, *p)).collect();
                let (mock, mock_error) = match s.genfill.endpoint(lcc_genfill::cloud::DEFAULT) {
                    Ok(at) => (at.is_mock(), None),
                    Err(e) => (false, Some(e)),
                };
                Ok(json!({"providers": list, "mock": mock, "mockError": mock_error, "running": s.genfill.running()}))
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = s;
                Ok(json!({"providers": [], "mock": false, "running": false}))
            }
        }),
        cmd!(query "genfill.setKey", "Set Generative Fill API Key", [], None, "{}: always refused: a service's API key is saved or removed only by the user in Settings ▸ Generative Fill; scripts use the environment variable (genfill.providers → keyEnv)", |_| Ok(()), |_, _| Err(bad(
            "genfill.setKey",
            "API keys are entered by the user in Settings ▸ Generative Fill; scripts set the service's environment variable",
        ))),
        cmd!(query "genfill.consent", "Generative Fill Consent", [], None, "{provider, accept: bool}: for local, enable or disable the downloaded model. For online services only `accept: false` (withdraw): accepting a service's terms is the user's press on Send in the app → {provider, consented}", |_| Ok(()), |s, p| {
            let c = "genfill.consent";
            #[cfg(not(target_arch = "wasm32"))]
            {
                let pr = provider(p, c)?;
                let accept = p.get("accept").and_then(Value::as_bool).ok_or_else(|| bad(c, "missing bool `accept`"))?;
                if !pr.is_local() && accept {
                    return Err(bad(c, "a service's terms are accepted by the user in the app, on the first send to it"));
                }
                if pr.is_local() && accept && (!s.segmenter.open_model_installed("flux2-klein") || !lcc_genfill::local::available()){return Err(bad(c,"Download FLUX.2 klein first in a build with ONNX Runtime"))}
                s.genfill_consent(pr.info().id, accept).map_err(|e| bad(c, e))?;
                Ok(json!({"provider": pr.info().id, "consented": s.genfill.consented(pr.info().id)}))
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = (s, p);
                Err(bad(c, "generative fill is not available in the web version"))
            }
        }),
        cmd!(query "genfill.plan", "Generative Fill Estimate", [], None, "{index? (the selected spot), provider?, mode?: remove|fill (remove), variations?: 1..4 (1), prompt?, previewPath?: write the crop as it would be sent (a new .png file; an existing file is refused) and its mask (….mask.png)}: what Generate would send and cost (always one crop in one request; an area too large for one is an error, sending nothing); sends nothing → {provider, requests, images, areas, usd, usdTotal (every area Generate would send), upTo, pricesChecked, scale, soft, crop: {x, y, w, h, sentW, sentH}, warnings, consented, configured}", has_active, |s, p| {
            let c = "genfill.plan";
            #[cfg(not(target_arch = "wasm32"))]
            {
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let i = spot_index(s, p, c)?;
                let pr = provider(p, c)?;
                let intent = lcc_genfill::cloud::Intent::of(fill_param(p, c)?, str_param(p, "prompt").unwrap_or_default());
                let (mut v, _) = plan_json(s, id, i, pr, f64_or(p, "variations", 1.0) as u32, intent).map_err(|e| bad(c, e))?;
                v["consented"] = json!(s.genfill.consented(pr.info().id));
                v["configured"] = json!(s.genfill.configured(pr));
                if let Some(path) = str_param(p, "previewPath") {
                    let mpath = preview_paths(path).map_err(|e| bad(c, e))?;
                    let (w, h, rgb, mask) = s.genfill_preview(id, i, pr).map_err(|e| bad(c, e))?;
                    let png = lcc_genfill::cloud::util::png_encode(w, h, 3, &rgb).map_err(|e| bad(c, e))?;
                    let m = lcc_genfill::cloud::util::png_encode(w, h, 1, &mask).map_err(|e| bad(c, e))?;
                    write_previews(std::path::Path::new(path), &png, &mpath, &m).map_err(|e| bad(c, e))?;
                    v["previewPath"] = json!(path);
                    v["previewSize"] = json!([w, h]);
                }
                Ok(v)
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = (s, p);
                Err(bad(c, "generative fill is not available in the web version"))
            }
        }),
        cmd!(query "spot.generate", "Generate Fill", [], None, "{index? (the selected spot), provider?, mode?: remove|fill (remove), variations?: 1..4 (1), prompt? (mode remove: empty erases, text is an instruction edit inside the selection; mode fill: required, what to add inside the selection), all?: bool (also generate the photo's other Generate areas without a fill)}: provider `local` generates on this computer and stores the results as patches of the photo's own pixels; the spot becomes Generative (one undo step each). In the app it runs in the background (activity row with ✕) → {started}; elsewhere it waits → {generated: {id, variants, scale}, warnings}. Any online service is refused, whatever the parameters: sending to a paid service needs the user's press on Send in the app. Never journaled or replayed.", has_active, |s, p| {
            let c = "spot.generate";
            #[cfg(not(target_arch = "wasm32"))]
            {
                let pr = provider(p, c)?;
                if !pr.is_local() {
                    return Err(bad(c, crate::genfill_send::NEEDS_PRESS));
                }
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let i = spot_index(s, p, c)?;
                let mut areas = s.genfill_areas(id, i);
                if !bool_or(p, "all", false) {
                    areas.truncate(1);
                }
                let wanted = crate::genfill_send::Wanted {
                    photo: id,
                    job: crate::genfill_send::WantedJob::Areas(areas),
                    provider: pr.info().id.to_string(),
                    prompt: str_param(p, "prompt").unwrap_or_default().to_string(),
                    fill: fill_param(p, c)?,
                    variations: f64_or(p, "variations", 1.0).clamp(1.0, f64::from(crate::genfill::MAX_VARIATIONS)) as u32,
                };
                match s.genfill_run_local(wanted).map_err(|e| bad(c, e))? {
                    None => Ok(json!({"started": true})),
                    Some(g) => Ok(json!({"generated": {"id": g.fill.id, "variants": g.fill.variants, "scale": g.fill.scale}, "warnings": g.warnings})),
                }
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = (s, p);
                Err(bad(c, "generative fill is not available in the web version"))
            }
        }),
        cmd!(query "genfill.status", "Generative Fill Status", [], None, "{} → {running, done, total, provider, last: {ok, warnings?, error?}}", |_| Ok(()), |s, _| {
            let (running, done, total, provider) = match &s.genfill.job {
                Some(j) => match j.state() {
                    crate::genfill::JobState::Running { done, total } => (true, done, total, Some(j.provider.clone())),
                    _ => (false, 0, 0, Some(j.provider.clone())),
                },
                None => (false, 0, 0, None),
            };
            let last = match &s.genfill.last {
                Some(Ok(g)) => json!({"ok": true, "warnings": g.warnings, "id": g.fill.id}),
                Some(Err(e)) => json!({"ok": false, "error": e}),
                None => Value::Null,
            };
            Ok(json!({"running": running, "done": done, "total": total, "provider": provider, "last": last}))
        }),
        cmd!(query "genfill.cancel", "Cancel Generative Fill", [], None, "{} → {cancelled}", |_| Ok(()), |s, _| Ok(json!({"cancelled": s.genfill_cancel()}))),
        cmd!(
            "spot.variation",
            "Choose Generated Variation",
            [],
            None,
            "{index? (the selected spot), variant?: 0-based (of the generation shown), result?: 0-based (of every generation's results: Generate Again keeps the earlier ones), delta?: ±1 (through every result)}: which generated result a Generative spot shows → {variant, variants, result, results, id}",
            has_active,
            |s, p| {
                let c = "spot.variation";
                let i = spot_index(s, p, c)?;
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
                let g = d.spots.get_mut(i).and_then(|sp| sp.generated.as_mut()).ok_or_else(|| bad(c, "this spot has no generated variations"))?;
                let (total, at) = g.results();
                let k =
                    match (p.get("variant").and_then(Value::as_i64), p.get("result").and_then(Value::as_i64), p.get("delta").and_then(Value::as_i64))
                    {
                        (Some(v), _, _) => {
                            let n = i64::from(g.variants.max(1));
                            if !(0..n).contains(&v) {
                                return Err(bad(c, format!("variant must be 0..{}", n - 1)));
                            }
                            i64::from(at) - i64::from(g.variant) + v
                        }
                        (None, Some(r), _) => r,
                        (None, None, Some(dl)) => (i64::from(at) + dl).rem_euclid(i64::from(total.max(1))),
                        (None, None, None) => return Err(bad(c, "give `variant`, `result` or `delta`")),
                    };
                if !(0..i64::from(total)).contains(&k) || !g.choose(k as u32) {
                    return Err(bad(c, format!("result must be 0..{}", total.saturating_sub(1))));
                }
                let (results, result) = g.results();
                let out = json!({"variant": g.variant, "variants": g.variants, "result": result, "results": results, "id": g.id});
                s.set_develop(id, d, "Choose Variation")?;
                Ok(out)
            }
        ),
        cmd!(
            "spot.putBack",
            "Put Back Generated Fill",
            [],
            None,
            "{index? (the selected spot)}: put a Generative spot that was moved or resized since its fill was generated back where the fill was made, so it shows again (one undo step) → {index, shown}",
            has_active,
            |s, p| {
                let c = "spot.putBack";
                let i = spot_index(s, p, c)?;
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                s.genfill_put_back(id, i).map_err(|e| bad(c, e))?;
                let shown = s.develop_of(id).and_then(|d| d.spots.get(i).map(|sp| sp.shown_gen().is_some())).unwrap_or(false);
                Ok(json!({"index": i, "shown": shown}))
            }
        ),
        cmd!(query "genfill.results", "Generated Fills of This Photo", [], None, "{}: every generated fill kept in the library for the active photo, newest first (each a paid result; none is ever deleted by the app) → {results: [{id, variants, provider, prompt, made (seconds since 1970), spot: index | null (the spot that keeps it), shown}]}", has_active, |s, _| {
            let c = "genfill.results";
            let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
            let list: Vec<Value> = s
                .genfill_results(id)
                .into_iter()
                .map(|f| json!({"id": f.id, "variants": f.variants, "provider": f.provider, "prompt": f.prompt, "made": f.made, "spot": f.spot, "shown": f.shown}))
                .collect();
            Ok(json!({"results": list}))
        }),
        cmd!(query "genfill.records", "Generative Fills on Record", [], None, "{}: the active photo's fills with a request still on record (a result not yet on the photo, or one that may have been billed), oldest first; reads only → {records: [{id, fillEdges, provider, prompt, keyHint, time (seconds since 1970), fetchable (the service can be asked for its result), ready (what arrived is on disk), maybeBilled, failure}], otherPhotos (other photos with records)}", has_active, |s, _| {
            let c = "genfill.records";
            let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
            let list: Vec<Value> = s
                .genfill_on_record(id)
                .into_iter()
                .map(|r| json!({"id": r.id, "fillEdges": r.edges, "provider": r.provider, "prompt": r.prompt, "keyHint": r.key_hint, "time": r.time, "fetchable": r.fetchable, "ready": r.ready, "maybeBilled": r.maybe_billed, "failure": r.failure}))
                .collect();
            Ok(json!({"records": list, "otherPhotos": s.genfill_other_on_record(id)}))
        }),
        cmd!(query "genfill.fetch", "Fetch Generative Fill Results", [], None, "{id? (one of genfill.records; else all of the active photo's)}: ask the service for the results it already made and put them on the photo. Free: sends none of the photo and asks for nothing new → {started}: true while it runs in the background", has_active, |s, p| {
            let c = "genfill.fetch";
            let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
            s.genfill_fetch(id, str_param(p, "id"), false).map_err(|e| bad(c, e))?;
            Ok(json!({"started": s.genfill.running() || s.edge_fill.running()}))
        }),
        cmd!(query "genfill.applyRecord", "Apply Generative Fill Result", [], None, "{id (genfill.records), resize?: bool (use a picture of another size than was asked for, stretched to fit)}: put a result on record on its photo (one undo step), fetching what is still at the service; sends none of the photo → {started}", has_active, |s, p| {
            let c = "genfill.applyRecord";
            let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
            let which = str_param(p, "id").ok_or_else(|| bad(c, "missing `id`"))?.to_string();
            s.genfill_fetch(id, Some(&which), bool_or(p, "resize", false)).map_err(|e| bad(c, e))?;
            Ok(json!({"started": s.genfill.running() || s.edge_fill.running()}))
        }),
        cmd!(
            "spot.restoreGenerated",
            "Restore Generated Fill",
            [],
            None,
            "{id: a generated fill's id (genfill.results)}: show that generated fill on the photo again: on the spot that keeps it, else on a new spot where it was made (one undo step) → {index}",
            has_active,
            |s, p| {
                let c = "spot.restoreGenerated";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let which = str_param(p, "id").ok_or_else(|| bad(c, "missing `id`"))?.to_string();
                let index = s.genfill_restore(id, &which).map_err(|e| bad(c, e))?;
                Ok(json!({"index": index}))
            }
        ),
        cmd!(
            "spot.fromMask",
            "Remove Masked Area",
            [],
            None,
            "{mask: id (a mask made for this removal; a selected mask is never assumed unless confirm), mode?: fill|generate (fill), deleteMask?: bool (true), confirm?: bool (a mask over 10 % of the photo, or one not named in `mask`, is refused until confirmed)}: turn a mask (an Object selection, a brushed mask…) into a Fill or Generative spot covering it (slightly grown to take in edges and shadows); one undo step → {index, dabs}",
            has_active,
            |s, p| {
                let c = "spot.fromMask";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let named = p.get("mask").and_then(Value::as_u64).map(|v| v as u32);
                let mid = named.or(s.active_mask).ok_or_else(|| bad(c, "no mask selected (give `mask`)"))?;
                let d = s.develop_of(id).ok_or_else(|| bad(c, "no photo"))?;
                let Some(mask) = d.masks.iter().find(|m| m.id == mid) else { return Err(bad(c, "no such mask")) };
                let mask_name = mask.name.clone();
                let mode = match str_param(p, "mode").unwrap_or("fill") {
                    "fill" => SpotMode::Fill,
                    "generate" => SpotMode::Generate,
                    m => return Err(bad(c, format!("mode must be fill or generate, not `{m}`"))),
                };
                let (spot, share) = spot_from_mask(s, id, mid, mode).map_err(|e| bad(c, e))?;
                // a removal the user did not ask for by name, or one that takes a big part of the photo, is confirmed first
                if !bool_or(p, "confirm", false)
                    && let Some(why) = large_removal(&mask_name, share, named.is_some())
                {
                    s.genfill.pending_removal = Some(crate::genfill::PendingRemoval {
                        mask: mid,
                        mode: str_param(p, "mode").unwrap_or("fill").to_string(),
                        question: why.clone(),
                    });
                    return Err(bad(c, why));
                }
                let mut d = (*d).clone();
                if bool_or(p, "deleteMask", true) {
                    d.masks.retain(|m| m.id != mid);
                }
                let dabs = spot.points.len();
                d.spots.push(spot);
                let n = d.spots.len();
                s.set_develop(id, d, "Remove Masked Area")?;
                if bool_or(p, "deleteMask", true) && s.active_mask == Some(mid) {
                    s.active_mask = None;
                }
                s.active_spot = Some(n - 1);
                s.spot_picked = None;
                Ok(json!({"index": n - 1, "dabs": dabs}))
            }
        ),
        cmd!(
            "spot.detectObject",
            "Remove Detected Object",
            [],
            None,
            "{points: [[x,y],…] (a Remove brush stroke, normalized), mode?: fill|generate (fill)}: Remove ▸ Detect Objects: the stroke picks the object under it (a few of its points are Object clicks for SAM 3, or SAM 2.1 when that is the chosen Object model) and the selection becomes a Fill or Generative spot, as `spot.fromMask` makes it. Without an Object model it is a ModelMissing error (its download is offered); in the app it returns {pending: true, mask} and the spot appears when the object is found",
            has_active,
            |s, p| {
                let c = "spot.detectObject";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let mode = match str_param(p, "mode").unwrap_or("fill") {
                    m @ ("fill" | "generate") => m,
                    m => return Err(bad(c, format!("mode must be fill or generate, not `{m}`"))),
                };
                let stroke: Vec<[f64; 2]> = p
                    .get("points")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|q| Some([q.get(0)?.as_f64()?, q.get(1)?.as_f64()?]))
                            .filter(|q| q[0].is_finite() && q[1].is_finite())
                            .map(|q| [q[0].clamp(0.0, 1.0), q[1].clamp(0.0, 1.0)])
                            .take(MAX_STROKE_POINTS)
                            .collect()
                    })
                    .unwrap_or_default();
                if stroke.is_empty() {
                    return Err(bad(c, "paint over the object first (`points`)"));
                }
                // checked first so a missing model is a ModelMissing error before anything is changed
                s.segmenter.require_object_model()?;
                let out = s.execute("mask.add", &json!({"kind": "object", "points": prompt_points(&stroke), "name": "Detected object"}))?;
                let mid = out["activeMask"].as_u64().and_then(|m| u32::try_from(m).ok()).ok_or_else(|| bad(c, "the object mask was not created"))?;
                if out["pending"] == true {
                    s.segmenter.then_remove = Some((id, mid, mode.to_string()));
                    return Ok(json!({"pending": true, "mask": mid}));
                }
                match s.execute("spot.fromMask", &json!({"mask": mid, "mode": mode, "deleteMask": true})) {
                    Ok(v) => Ok(v),
                    Err(e) => {
                        // nothing was found under the stroke: leave no empty mask behind (a removal waiting for the
                        // user's yes keeps its mask)
                        if s.genfill.pending_removal.as_ref().is_none_or(|p| p.mask != mid) {
                            let _ = s.execute("mask.delete", &json!({"id": mid}));
                        }
                        Err(e)
                    }
                }
            }
        ),
    ]
}

/// Most stroke points one Detect Objects call reads.
const MAX_STROKE_POINTS: usize = 4096;
/// Most Object clicks a stroke becomes.
const MAX_PROMPT_POINTS: usize = 8;

/// A stroke's points thinned to at most [`MAX_PROMPT_POINTS`] evenly spaced ones: the Object clicks.
fn prompt_points(stroke: &[[f64; 2]]) -> Vec<[f64; 2]> {
    if stroke.len() <= MAX_PROMPT_POINTS {
        return stroke.to_vec();
    }
    let last = stroke.len() - 1;
    (0..MAX_PROMPT_POINTS).filter_map(|i| stroke.get(i * last / (MAX_PROMPT_POINTS - 1)).copied()).collect()
}

/// A removal covering more than this share of the photo is asked about before it is made.
pub const LARGE_REMOVAL: f64 = 0.10;

/// The question to put to the user before a removal that takes `share` of the photo (0..1) from mask `name`,
/// or `None` when it is small and was asked for by name.
pub fn large_removal(name: &str, share: f64, named: bool) -> Option<String> {
    let pct = (share * 100.0).round();
    if share > LARGE_REMOVAL {
        Some(format!("Remove the whole '{name}' mask area, {pct}% of the photo? Paint a smaller area, or confirm it (confirm: true)."))
    } else if !named {
        Some(format!("Remove the selected '{name}' mask area ({pct}% of the photo)? Choose the area to remove, or confirm it (confirm: true)."))
    } else {
        None
    }
}

/// Most dabs a spot made from a mask gets.
const MAX_DABS: usize = 900;
/// Long edge of the render the mask is read from.
const MASK_EDGE: usize = 1024;

/// A spot whose dabs cover mask `mid` of photo `id` (read at [`MASK_EDGE`] px, uncropped).
fn spot_from_mask(s: &mut Session, id: crate::PhotoId, mid: u32, mode: SpotMode) -> std::result::Result<(Spot, f64), String> {
    use lcc_pipeline::{MaskView, Overlay};
    let mut job = s.render_job(id, MASK_EDGE, MASK_EDGE, false, false).ok_or("no photo")?;
    job.request.overlay =
        Overlay::Mask { id: u16::try_from(mid).map_err(|_| "unusable mask id")?, view: MaskView::WhiteOnBlack, color: [255, 255, 255], opacity: 100 };
    job.key ^= 0x6d61_736b_7370_6f74;
    let img = job.run().rendered?.image;
    let (w, h) = (img.width, img.height);
    let inside: Vec<bool> = img.data.iter().map(|p| p[0] > 127).collect();
    let area = inside.iter().filter(|v| **v).count();
    if area == 0 {
        return Err("the mask is empty: select something first".into());
    }
    // a grid of dabs over the mask, close enough that their discs leave no gap
    let step = ((area as f64 / MAX_DABS as f64).sqrt().ceil() as usize).max(3);
    let r = step as f64 * 0.75;
    let p = s.catalog.photo(id).ok_or("no photo")?;
    let to_norm = crate::media::render_frame(p).out_to_norm(w, h);
    let mut points = Vec::new();
    for y in (step / 2..h).step_by(step) {
        for x in (step / 2..w).step_by(step) {
            // a dab where any pixel of its cell is in the mask
            let hit = (y.saturating_sub(step / 2)..(y + step / 2 + 1).min(h))
                .any(|yy| (x.saturating_sub(step / 2)..(x + step / 2 + 1).min(w)).any(|xx| inside.get(yy * w + xx).copied().unwrap_or(false)));
            if hit {
                points.push(to_norm.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5)));
            }
        }
    }
    let size = (r / w.max(h) as f64).clamp(super::masks::SPOT_SIZE.0, super::masks::SPOT_SIZE.1);
    let share = area as f64 / (w * h).max(1) as f64;
    Ok((Spot { mode, points, size, feather: 30.0, opacity: 100.0, source_offset: None, auto: None, generated: None, selection: None }, share))
}
