//! What the person does in the app, for the engine's tests: save a key, and plan a send and press Send.

use serde_json::{Value, json};

use super::{Wanted, WantedJob, send_by_user, set_key_by_user};
use crate::Session;

/// Save `key` for `provider` and accept its terms, as Settings and the first send do.
pub(crate) fn set_up(s: &mut Session, provider: &str, key: &str) {
    set_key_by_user(s, provider, Some(key)).unwrap();
    s.genfill_consent(provider, true).unwrap();
}

/// What a press on Generate or Remove would send, from `spot.generate`'s parameters.
pub(crate) fn wanted(s: &Session, p: &Value) -> Wanted {
    let photo = s.active().unwrap();
    let index = p["index"].as_u64().map(|i| i as usize).or(s.active_spot).unwrap();
    let mut areas = s.genfill_areas(photo, index);
    if p["all"] != true {
        areas.truncate(1);
    }
    Wanted {
        photo,
        job: WantedJob::Areas(areas),
        provider: p["provider"].as_str().unwrap_or("openai").into(),
        prompt: p["prompt"].as_str().unwrap_or_default().into(),
        fill: p["mode"] == "fill",
        variations: p["variations"].as_u64().unwrap_or(1) as u32,
    }
}

/// Plan `wanted`, wait for the plan, and press Send.
pub(crate) fn send(s: &mut Session, wanted: Wanted) -> Result<(), String> {
    s.genfill_plan_start(wanted)?;
    // what was waiting is being fetched: there is nothing to press
    if !s.genfill_planning() {
        return Ok(());
    }
    let started = std::time::Instant::now();
    loop {
        if let Some(planned) = s.genfill_plan_poll() {
            planned?;
            break;
        }
        assert!(started.elapsed().as_secs() < 60, "the plan never came");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let id = s.genfill_plan_view().ok_or("no plan")?.id;
    send_by_user(s, &id)
}

/// Generate as the person would, answering as `spot.generate` did: `{started}` in the app's mode, else the result.
pub(crate) fn generate(s: &mut Session, p: Value) -> Result<Value, String> {
    let wanted = wanted(s, &p);
    send(s, wanted)?;
    if s.genfill.background {
        return Ok(json!({"started": true}));
    }
    match s.genfill.last.clone() {
        Some(Ok(g)) => Ok(json!({"generated": {"id": g.fill.id, "variants": g.fill.variants, "scale": g.fill.scale}, "warnings": g.warnings})),
        Some(Err(e)) => Err(e),
        None => Err("the send ended without a result".into()),
    }
}

/// Fill Edges with a service, as the person would.
pub(crate) fn fill_edges(s: &mut Session, provider: &str, prompt: &str) -> Result<(), String> {
    let photo = s.active().ok_or("no active photo")?;
    let wanted = Wanted { photo, job: WantedJob::Edges, provider: provider.into(), prompt: prompt.into(), fill: !prompt.is_empty(), variations: 1 };
    send(s, wanted)
}
