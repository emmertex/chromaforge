//! Sending to an image service (`docs/generative-fill.md`, "What is sent, and when").
//!
//! The one way a photo's pixels and a prompt leave for a service:
//!
//! 1. A send is planned from the full-size photo ([`Session::genfill_plan_start`]): the pictures and masks that would be
//!    posted, the prompt, service, models, account and price ([`PlanView`]). Planning sends nothing.
//! 2. The person presses Send in the app: [`send_by_user`], which no command reaches. It is the only place an approval
//!    naming a service is made.
//! 3. The runner posts the plan's bytes. Before each request of a run over areas it asks whether the photo, the
//!    library, the consent and the key are still the ones approved, and whether the user cancelled. Fill Edges is one
//!    request, made at once: those were checked by the press; taking back consent or changing the key cancels it.
//!    Cancel also breaks off a request that has not fully left.
//!
//! The model on this computer runs the same plans without a press (its approval refuses every other provider). Nothing
//! outside this module calls `lcc_genfill::cloud::post_generation`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use lcc_catalog::PhotoId;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::json;

#[cfg(not(target_arch = "wasm32"))]
use crate::EngineError;
use crate::Session;
#[cfg(target_arch = "wasm32")]
use crate::genfill::Generated;
use crate::genfill::JobState;

/// How long a plan may wait for its Send before it is made again.
pub const PLAN_TTL: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// What a command, script or control client is told when it asks for a send.
pub const NEEDS_PRESS: &str = "sending to a paid service needs you to press Send in the app";

/// What to send: which areas (or Fill Edges) of which photo, to which service.
#[derive(Clone, Debug, PartialEq)]
pub struct Wanted {
    pub photo: PhotoId,
    pub job: WantedJob,
    pub provider: String,
    pub prompt: String,
    /// Generate (invent what the prompt says), else Remove.
    pub fill: bool,
    pub variations: u32,
}

impl Wanted {
    /// The results each area is sent for: what was chosen, within what one Generate makes and the service can give.
    pub fn results(&self) -> u32 {
        let n = self.variations.clamp(1, crate::genfill::MAX_VARIATIONS);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(p) = lcc_genfill::cloud::Provider::from_id(&self.provider) {
            return lcc_genfill::cloud::variations_for(p, lcc_genfill::cloud::Intent::of(self.fill, &self.prompt), n);
        }
        n
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum WantedJob {
    /// Spots, as `(index, stroke key)`, in the order they are sent.
    Areas(Vec<(usize, u64)>),
    /// The area of the crop past the photo.
    Edges,
}

/// What a send comes to.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Totals {
    pub areas: u32,
    pub requests: u32,
    pub images: u32,
    /// The price in US cents, rounded up; `None`: not known.
    pub cents: Option<u64>,
    /// The price is the most it can come to.
    pub up_to: bool,
    /// Areas left for another send ([`crate::genfill::MAX_REQUESTS`]).
    pub left_out: u32,
}

impl Totals {
    pub fn usd(&self) -> Option<f64> {
        self.cents.map(|c| c as f64 / 100.0)
    }
}

/// What the Send dialog shows of a planned send. The pictures are read one at a time
/// ([`Session::genfill_plan_picture`]).
#[derive(Clone, Debug, PartialEq)]
pub struct PlanView {
    /// Single use.
    pub id: String,
    pub photo: PhotoId,
    pub edges: bool,
    pub provider: String,
    pub models: Vec<String>,
    /// The server it goes to.
    pub host: String,
    pub mock: bool,
    pub key_from_env: bool,
    /// The key's last four characters.
    pub key_hint: String,
    pub prompt: String,
    /// Remove with no instruction: the service's erase model, no prompt.
    pub erase: bool,
    pub variations: u32,
    pub totals: Totals,
    /// The lowest resolution of any area (sent size ÷ native size).
    pub scale: f64,
    /// Areas that could not be planned, and why.
    pub skipped: Vec<String>,
    /// Fills made earlier for one of these areas that no spot shows: restoring one is free.
    pub restorable: Vec<String>,
    /// Fills of this photo with requests still on record: any rules out sending without being asked.
    pub open: u32,
    /// Of these areas, those an earlier request got no result for and may have billed.
    pub maybe_billed: u32,
    pub pictures: usize,
}

/// A fill with requests still on record ([`Session::genfill_on_record`]).
#[derive(Clone, Debug, PartialEq)]
pub struct OnRecord {
    pub id: String,
    pub edges: bool,
    pub provider: String,
    pub prompt: String,
    pub key_hint: String,
    /// Seconds since 1970.
    pub time: u64,
    /// The service can be asked for a result of it.
    pub fetchable: bool,
    /// Pictures of it are on disk, waiting to be applied.
    pub ready: bool,
    /// A request of it got no result and may have been billed.
    pub maybe_billed: bool,
    pub failure: Option<String>,
}

/// A running or finished send of one photo's areas.
pub struct Job {
    pub photo: PhotoId,
    pub provider: String,
    /// The area being worked on: `(spot index, stroke key)`.
    area: Mutex<(usize, u64)>,
    state: Mutex<JobState>,
    /// Send nothing more (the local model also stops at once).
    cancel: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    run: native::Run,
}

impl Job {
    pub fn state(&self) -> JobState {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
    pub fn area(&self) -> (usize, u64) {
        *self.area.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn set(&self, s: JobState) {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = s;
    }
}

/// Planning and the planned send waiting for its press.
#[derive(Default)]
pub struct SendState {
    #[cfg(not(target_arch = "wasm32"))]
    planning: Option<Arc<native::Planning>>,
    #[cfg(not(target_arch = "wasm32"))]
    ready: Option<Box<native::SendPlan>>,
    /// The generations whose fetch got nothing since the app started: a press no longer stops at fetching them, and
    /// the Send window says they may have been billed.
    #[cfg(not(target_arch = "wasm32"))]
    stuck: std::collections::HashSet<String>,
}

/// The person pressed Send on plan `id`: records their consent to the service's terms if it is their first send to it,
/// and starts the send. Not a command; only the app's own button (and tests) call it.
pub fn send_by_user(s: &mut Session, id: &str) -> Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        person(s, "genfill.send", |s| s.genfill_send_approved(id))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, id);
        Err(WEB.into())
    }
}

/// The person chose to throw away the result on record `generation` of `photo`: it was paid for, or may have been, and
/// cannot be got back. Not a command.
pub fn dismiss_by_user(s: &mut Session, photo: PhotoId, generation: &str) -> Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        person(s, "genfill.dismiss", |s| s.genfill_dismiss(photo, generation))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, photo, generation);
        Err(WEB.into())
    }
}

/// The person saved (`Some`) or removed (`None`) their key for `provider` in the app. Not a command; scripts use the
/// environment variable.
pub fn set_key_by_user(s: &mut Session, provider: &str, key: Option<&str>) -> Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let p = lcc_genfill::cloud::Provider::parse(provider)?;
        person(s, "genfill.setKey", |s| {
            s.genfill.keys.set(p, key)?;
            s.edge_fill_stop_sending(p.info().id);
            Ok(())
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, provider, key);
        Err(WEB.into())
    }
}

/// Run a person's action with the library guards every command has.
#[cfg(not(target_arch = "wasm32"))]
fn person(s: &mut Session, id: &str, f: impl FnOnce(&mut Session) -> Result<(), String>) -> Result<(), String> {
    s.execute_fn(id, |s| f(s).map(|()| json!({})).map_err(EngineError::Other)).map(|_| ()).map_err(|e| match e {
        EngineError::Other(msg) => msg,
        e => e.to_string(),
    })
}

#[cfg(target_arch = "wasm32")]
const WEB: &str = "generative fill is not available in the web version";

impl Session {
    /// The photo's areas a Generate of spot `index` sends: that one, then every other Generate spot without a fill.
    pub fn genfill_areas(&self, photo: PhotoId, index: usize) -> Vec<(usize, u64)> {
        let Some(p) = self.catalog.photo(photo) else { return Vec::new() };
        let Some(first) = p.develop.spots.get(index) else { return Vec::new() };
        let mut out = vec![(index, first.stroke_key())];
        for (i, key) in self.genfill_waiting(photo, index) {
            if !out.iter().any(|(_, k)| *k == key) {
                out.push((i, key));
            }
        }
        out
    }

    /// The person saw a failure of these areas and asked to try again: what to plan. Only while that photo is the
    /// active one, and without the areas given a fill since (restoring one is free; this would buy it again).
    pub fn genfill_retry(&self) -> Option<Wanted> {
        let (wanted, fills) = self.genfill.retry.as_ref().filter(|(w, _)| self.active() == Some(w.photo))?;
        let WantedJob::Areas(areas) = &wanted.job else { return Some(wanted.clone()) };
        let areas: Vec<(usize, u64)> =
            areas.iter().zip(fills).filter(|((i, k), then)| !self.genfill_given_a_fill(wanted.photo, *i, *k, then)).map(|(area, _)| *area).collect();
        (!areas.is_empty()).then(|| Wanted { job: WantedJob::Areas(areas), ..wanted.clone() })
    }

    /// The generations the area keeps (the one shown and the earlier ones).
    fn genfill_fill_ids(&self, photo: PhotoId, index: usize, stroke: u64) -> Vec<String> {
        let Some(p) = self.catalog.photo(photo) else { return Vec::new() };
        let spots = &p.develop.spots;
        let spot = spots.get(index).filter(|s| s.stroke_key() == stroke).or_else(|| spots.iter().find(|s| s.stroke_key() == stroke));
        spot.and_then(|s| s.generated.as_ref()).map(|g| g.generations().into_iter().map(|g| g.id).collect()).unwrap_or_default()
    }

    /// Whether the area has a generation it did not have when `then` was taken (restoring one, say). Undoing one, or
    /// showing an earlier one, is not that.
    fn genfill_given_a_fill(&self, photo: PhotoId, index: usize, stroke: u64, then: &[String]) -> bool {
        self.genfill_fill_ids(photo, index, stroke).iter().any(|id| !then.contains(id))
    }
}

#[cfg(target_arch = "wasm32")]
impl Session {
    pub fn genfill_estimate(&self, _: &Wanted) -> Result<Totals, String> {
        Err(WEB.into())
    }
    pub fn genfill_plan_start(&mut self, _: Wanted) -> Result<(), String> {
        Err(WEB.into())
    }
    pub fn genfill_planning(&self) -> bool {
        false
    }
    pub fn genfill_plan_poll(&mut self) -> Option<Result<(), String>> {
        None
    }
    pub fn genfill_plan_view(&self) -> Option<PlanView> {
        None
    }
    pub fn genfill_plan_picture(&self, _: usize) -> Option<(usize, usize, &[u8], &[u8])> {
        None
    }
    pub fn genfill_plan_drop(&mut self) {}
    pub fn genfill_basis(&self, _: &Wanted) -> Option<u64> {
        None
    }
    pub fn genfill_poll(&mut self) -> Option<Result<Generated, String>> {
        None
    }
    pub fn genfill_fetch(&mut self, _: PhotoId, _: Option<&str>, _: bool) -> Result<(), String> {
        Err(WEB.into())
    }
    pub fn genfill_on_record(&self, _: PhotoId) -> Vec<OnRecord> {
        Vec::new()
    }
    pub fn genfill_answer_waiting(&mut self) {}
    pub fn genfill_run_local(&mut self, _: Wanted) -> Result<Option<Generated>, String> {
        Err(WEB.into())
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::{EdgeSend, post_edges};

#[cfg(not(target_arch = "wasm32"))]
mod native;

// (two attributes each: clippy's allowance for tests sees a plain `cfg(test)` only)
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod testing;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests;
