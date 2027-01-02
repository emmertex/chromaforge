//! [`super`]'s native half: the plan, the approval, and the runner that posts.

use crate::genfill_upload::{Scrub, Turn};
use lcc_pipeline::genpatch::GenStore;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use lcc_catalog::PhotoId;
use lcc_develop::{DevelopSettings, Spot, SpotMode};
use lcc_genfill::PatchLayer;
use lcc_genfill::cloud::keys::KeySource;
use lcc_genfill::cloud::{Accepted, Control, Endpoint, GenError, Image, Intent, Journal, Outcome, Posting, Price, Provider, Request};
use lcc_raster::Rgb32f;

use super::{Job, NEEDS_PRESS, OnRecord, PLAN_TTL, PlanView, Totals, Wanted, WantedJob};
use crate::activity::Cancel;
use crate::genfill::{Generated, JobState, Limits, MAX_REQUESTS, MAX_VARIATION_BYTES, PatchCache, Plan, Record};
use crate::genfill_records as records;
use crate::{Session, genfill};

/// What a plan and a send say when the photo is not as it was approved.
pub(super) const CHANGED: &str = "the photo changed: look again";
/// The longest wait for the next bytes of a reply, and for one area's whole generation.
const STALL: Duration = Duration::from_secs(180);
const DEADLINE: Duration = Duration::from_secs(600);

/// A price in whole US cents, rounded up: never shown under what was computed.
pub(crate) fn cents(usd: f64) -> u64 {
    // (the float to integer cast saturates; NaN is 0)
    (usd * 100.0 - 1e-6).ceil() as u64
}

/// A send's totals as its areas are added.
pub(super) struct Tally {
    pub(super) totals: Totals,
    /// `None` once any area's price is not known.
    usd: Option<f64>,
}

impl Tally {
    pub(super) fn new() -> Tally {
        Tally { totals: Totals::default(), usd: Some(0.0) }
    }

    /// Add one area sent at `send` with `n` results. `false` when it no longer fits this send (a service's send has at
    /// most [`MAX_REQUESTS`] requests).
    pub(super) fn add(&mut self, p: Provider, intent: Intent, send: (usize, usize), n: u32) -> bool {
        let requests = lcc_genfill::cloud::requests_for(p, n, intent == Intent::Erase);
        if !p.is_local() && (self.totals.left_out > 0 || self.totals.requests.saturating_add(requests) > MAX_REQUESTS) {
            self.totals.left_out += 1;
            return false;
        }
        self.totals.areas += 1;
        self.totals.requests += requests;
        self.totals.images += n;
        let price: Option<Price> = lcc_genfill::cloud::price(p, intent, send, send, n);
        self.usd = self.usd.zip(price).map(|(sum, x)| sum + x.usd);
        self.totals.up_to |= price.is_some_and(|x| x.upper_bound);
        true
    }

    fn finish(mut self) -> Totals {
        self.totals.cents = self.usd.map(cents);
        self.totals
    }
}

/// What a plan is built from, taken from the session on its thread.
pub(crate) struct BuildInput {
    wanted: Wanted,
    provider: Provider,
    intent: Intent,
    prompt: String,
    n: u32,
    settings: Arc<DevelopSettings>,
    source: crate::media::SourceRef,
    header: lcc_pipeline::SourceInfo,
    /// The patches the photo shows, which its uploads hold.
    patches: Option<GenStore>,
    /// The areas, each with the spot as it is now.
    spots: Vec<(usize, u64, Spot)>,
    /// The photo's generative fill folder.
    dir: PathBuf,
    /// Which opening of which library this is of.
    library: u64,
    /// Everything that changes what is sent ([`Session::genfill_basis`]).
    basis: u64,
    key: String,
    key_source: KeySource,
    endpoint: Endpoint,
    models: Vec<String>,
    restorable: Vec<String>,
    /// The file it is cut from: width, height, size.
    file: (u32, u32, u64),
    /// Where on the file each area's stroke is.
    footings: Vec<(u64, [f64; 5])>,
    /// Generations of this photo with requests still on record, and how many of those areas may have been billed for
    /// nothing.
    open: u32,
    maybe_billed: u32,
}

/// One area, ready to post: the request holds the picture and mask as they are sent.
struct AreaItem {
    index: usize,
    stroke: u64,
    spot: Spot,
    plan: Plan,
    request: Request,
    neutral: lcc_genfill::Neutral,
    /// The area of what was uploaded, for matching the result to it.
    base: Rgb32f,
    /// Where the patch must weigh nothing ([`genfill::AreaUpload::keep_out`]).
    keep_out: Vec<bool>,
    /// The Rotate and Flip the upload was sent with.
    turn: Turn,
    /// The generation's id: the name of its files.
    id: String,
}

struct EdgeItem {
    prepared: crate::expand::EdgePrepared,
    request: Request,
    id: String,
}

enum Items {
    Areas(Vec<AreaItem>),
    Edges(Box<EdgeItem>),
}

/// A send as it will be made: built once, never changed.
pub(crate) struct SendPlan {
    view: PlanView,
    input: BuildInput,
    items: Items,
    made: web_time::Instant,
}

impl SendPlan {
    fn request(&self, i: usize) -> Option<&Request> {
        match &self.items {
            Items::Areas(a) => a.get(i).map(|a| &a.request),
            Items::Edges(e) => (i == 0).then_some(&e.request),
        }
    }
}

/// Leave to post a plan. A plan for a service gets one from [`Session::genfill_send_approved`] alone, which only the
/// app's Send button reaches ([`super::send_by_user`]).
pub(crate) struct Approved {
    plan: Box<SendPlan>,
}

impl Approved {
    /// The model on this computer needs no press: nothing leaves it. Every other provider is refused.
    fn local(plan: SendPlan) -> Result<Approved, String> {
        if !plan.input.provider.is_local() {
            return Err(NEEDS_PRESS.into());
        }
        Ok(Approved { plan: Box::new(plan) })
    }
}

/// What a run starts from.
pub(crate) enum Outgoing {
    Approved(Approved),
    /// The model on this computer: planned on the run's own thread.
    Local(Box<BuildInput>),
    /// Results a service already made: fetched and applied. Nothing is posted.
    Recover(Box<Recovery>),
}

/// What fetching and applying results on record takes.
pub(crate) struct Recovery {
    library: u64,
    /// The photo's generative fill folder.
    dir: PathBuf,
    /// Use a picture of another size than was asked for.
    resize: bool,
    /// Areas as `(spot index, stroke key, the generations to recover)`.
    areas: Vec<(usize, u64, Vec<String>)>,
    /// The Fill Edges generation to recover.
    edges: Option<String>,
    /// The key and server of each service a record names, or why there is none.
    access: Vec<(String, Result<(String, Endpoint), String>)>,
}

/// The name Fill Edges knows [`Outgoing`] by.
pub(crate) use Outgoing as EdgeSend;

impl Outgoing {
    /// The Fill Edges generation this only fetches.
    pub(crate) fn fetching_edges(&self) -> Option<String> {
        match self {
            Outgoing::Recover(rec) => rec.edges.clone(),
            _ => None,
        }
    }
}

/// Whether a plan made at `made` is too old to send at `now`.
pub(super) fn expired(made: web_time::Instant, now: web_time::Instant) -> bool {
    now.saturating_duration_since(made) >= PLAN_TTL
}

/// Build the plan of `input` from the full-size photo. Nothing is sent.
pub(crate) fn build(input: BuildInput, cancel: &AtomicBool) -> Result<SendPlan, String> {
    let stopped = || if cancel.load(Ordering::Relaxed) { Err("cancelled".to_string()) } else { Ok(()) };
    stopped()?;
    let source = input.source.load_source()?;
    let src = &source.image;
    let info = source.info_or(input.header.clone());
    stopped()?;
    let mut tally = Tally::new();
    let mut skipped = Vec::new();
    let mut scale = 1.0f64;
    let provider = input.provider;
    // what no upload may hold, and which way up the person sees the photo
    let scrub = Scrub::new(src.width, src.height, &input.settings, info.lens.as_ref(), input.patches.as_ref(), !provider.is_local())?;
    let items = if input.wanted.job == WantedJob::Edges {
        let rect = crate::expand::fill_area(&input.settings, info.lens.as_ref(), src.width, src.height).ok_or(crate::expand::NOTHING_TO_FILL)?;
        let mut prepared = crate::expand::edge_prepare(provider, src, rect, &scrub)?;
        let id = genfill::new_id(input.wanted.photo.0);
        let request = Request {
            width: prepared.send.0,
            height: prepared.send.1,
            rgb: std::mem::take(&mut prepared.rgb),
            mask: std::mem::take(&mut prepared.mask),
            prompt: input.prompt.clone(),
            intent: input.intent,
            variations: 1,
            seed: u64::from_str_radix(&id, 16).unwrap_or(1),
        };
        tally.add(provider, input.intent, prepared.send, 1);
        scale = prepared.k;
        Items::Edges(Box::new(EdgeItem { prepared, request, id }))
    } else {
        let lim = Limits::for_provider(provider);
        let mut items: Vec<AreaItem> = Vec::new();
        let mut held = 0usize;
        for (index, stroke, spot) in &input.spots {
            stopped()?;
            let plan = match genfill::plan(spot, &input.settings, info.lens.as_ref(), src.width, src.height, lim) {
                Ok(p) => p,
                // the area asked for is an error; another one is named and left
                Err(e) if items.is_empty() && skipped.is_empty() => return Err(e),
                Err(e) => {
                    skipped.push(e);
                    continue;
                }
            };
            let id = genfill::new_id(input.wanted.photo.0);
            let [x0, y0, x1, y1] = plan.rect;
            let bytes = (x1 - x0).saturating_mul(y1 - y0).saturating_mul(std::mem::size_of::<[f32; 3]>());
            // (the areas kept for matching take their own memory: what does not fit goes in another send)
            let full = !items.is_empty() && held.saturating_add(bytes) > MAX_VARIATION_BYTES;
            if full || !tally.add(provider, input.intent, plan.tile.send, input.n) {
                if full {
                    tally.totals.left_out += 1;
                }
                continue;
            }
            held = held.saturating_add(bytes);
            scale = scale.min(plan.scale);
            let up = genfill::area_upload(src, &plan, &scrub, *stroke)?;
            let request = Request {
                width: up.size.0,
                height: up.size.1,
                rgb: up.rgb,
                mask: up.mask,
                prompt: input.prompt.clone(),
                intent: input.intent,
                variations: input.n,
                seed: u64::from_str_radix(&id, 16).unwrap_or(1),
            };
            let (neutral, base, keep_out, turn) = (up.neutral, up.base, up.keep_out, scrub.turn());
            items.push(AreaItem { index: *index, stroke: *stroke, spot: spot.clone(), plan, request, neutral, base, keep_out, turn, id });
        }
        if items.is_empty() {
            return Err("the spot has no area".into());
        }
        Items::Areas(items)
    };
    stopped()?;
    let pictures = match &items {
        Items::Areas(a) => a.len(),
        Items::Edges(_) => 1,
    };
    let view = PlanView {
        id: genfill::new_id(input.wanted.photo.0),
        photo: input.wanted.photo,
        edges: input.wanted.job == WantedJob::Edges,
        provider: provider.info().id.to_string(),
        models: input.models.clone(),
        host: input.endpoint.base().to_string(),
        mock: input.endpoint.is_mock(),
        key_from_env: input.key_source == KeySource::Env,
        key_hint: hint(&input.key),
        prompt: input.prompt.clone(),
        erase: input.intent == Intent::Erase,
        variations: input.n,
        totals: tally.finish(),
        scale,
        skipped,
        restorable: input.restorable.clone(),
        open: input.open,
        maybe_billed: input.maybe_billed,
        pictures,
    };
    Ok(SendPlan { view, input, items, made: web_time::Instant::now() })
}

/// A key's last four characters.
fn hint(key: &str) -> String {
    let mut last: Vec<char> = key.chars().rev().take(4).collect();
    last.reverse();
    last.into_iter().collect()
}

/// A plan being built.
pub(super) struct Planning {
    cancel: Arc<AtomicBool>,
    result: Mutex<Option<Result<SendPlan, String>>>,
}

/// What the gate compares before each request.
struct Check {
    basis: u64,
    /// The areas of this send: their fills appearing is not a change.
    own: Vec<u64>,
    /// The generations each area kept when the send was planned (`(stroke, ids)`): one given another since is not
    /// paid for on top of it.
    fills: Vec<(u64, Vec<String>)>,
    key: String,
}

#[derive(Clone, PartialEq)]
enum Gate {
    Idle,
    /// The run waits to make its next request.
    Asking,
    Open,
    /// Nothing more is sent, and why.
    Shut(String),
}

/// One area's outcome, waiting to be put on the photo.
struct AreaDone {
    index: usize,
    stroke: u64,
    spot: Spot,
    outcome: Result<Generated, String>,
    /// Some of it is still to be had for nothing.
    owed: bool,
    /// The generation fetched from a record: it is put on its spot only when the spot has not moved on.
    recovered: Option<String>,
}

/// What is said of a result the service accepted and has not delivered.
const FETCHABLE: &str = "The service already made it: Retry within a few minutes fetches it without paying again.";
const FETCHABLE_EDGES: &str = "The service already made it: Fill Edges again within a few minutes fetches it without paying again.";
/// What is said after a fetch that got nothing: the next press plans a send.
const STILL_LISTED: &str =
    "It stays under Requests on record, where applying or fetching it is free. Remove or Generate sends a new request instead, and asks first.";

/// How a run ended.
#[derive(Default)]
struct RunEnd {
    not_sent: Vec<(usize, u64)>,
    /// Why the run stopped itself (not the user's Cancel).
    why: Option<String>,
}

/// A run's shared state.
pub(super) struct Run {
    wanted: Wanted,
    library: u64,
    /// Fetching results on record: nothing is posted.
    recovery: bool,
    /// `None` for the model on this computer and for fetching: nothing is sent.
    check: Option<Check>,
    areas: u32,
    /// What the plan left for another send, and why other areas could not be planned.
    left: Mutex<(u32, Vec<String>)>,
    gate: Mutex<Gate>,
    turned: Condvar,
    done: Mutex<VecDeque<AreaDone>>,
    end: Mutex<RunEnd>,
    /// An area that failed can be fetched without paying again.
    fetchable: AtomicBool,
    /// What the session applied and what failed, as the areas come in.
    applied: Mutex<Vec<Generated>>,
    failed: Mutex<Vec<(usize, u64, String)>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An area fill with `provider` still running on `photo`, for `session.genfill.job`: its cancel flag.
#[cfg(test)]
pub(super) fn running_for_test(session: &mut crate::Session, photo: PhotoId, provider: &str, wanted: Wanted) -> Arc<AtomicBool> {
    let cancel = Arc::new(AtomicBool::new(false));
    session.genfill.job = Some(Arc::new(Job {
        photo,
        provider: provider.to_string(),
        area: Mutex::new((0, 0)),
        state: Mutex::new(JobState::Running { done: 0, total: 1 }),
        cancel: cancel.clone(),
        run: Run {
            wanted,
            library: 0,
            recovery: false,
            check: None,
            areas: 1,
            left: Mutex::default(),
            gate: Mutex::new(Gate::Idle),
            turned: Condvar::new(),
            done: Mutex::default(),
            end: Mutex::default(),
            fetchable: AtomicBool::new(false),
            applied: Mutex::default(),
            failed: Mutex::default(),
        },
    }));
    cancel
}

impl Job {
    /// Wait for the session's yes to the next request. `false`: send nothing more.
    fn ask(self: &Arc<Job>) -> bool {
        let mut gate = lock(&self.run.gate);
        *gate = Gate::Asking;
        loop {
            // first, whatever the answer says: after Cancel nothing more is sent
            // (or the session let go of the run: nobody is left to answer)
            if self.cancel.load(Ordering::Relaxed) || Arc::strong_count(self) == 1 {
                return false;
            }
            match &*gate {
                Gate::Open => {
                    *gate = Gate::Idle;
                    return true;
                }
                Gate::Shut(why) => {
                    lock(&self.run.end).why = Some(why.clone());
                    return false;
                }
                Gate::Idle | Gate::Asking => {}
            }
            gate = self.run.turned.wait_timeout(gate, Duration::from_millis(50)).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

/// Whether `e` means no later request can work either (or may cost money for nothing): everything but a refusal of
/// one picture and a failure the service reports for one request.
fn stops_run(e: &GenError) -> bool {
    !matches!(e, GenError::Refused(_) | GenError::Failed(_))
}

/// Write the patches and record of what the model on this computer made for one area.
fn finish_local(input: &BuildInput, item: &AreaItem, images: &[Image], cache: &PatchCache) -> Result<Generated, String> {
    let count = images.len().min(input.n as usize);
    if count == 0 {
        return Err("the model made no image".into());
    }
    let provider = input.provider.info().id;
    let fill = records::area_fill(&item.id, count as u32, provider, &input.prompt, &item.spot, item.stroke, item.plan.scale);
    // one variation at a time, its copy of the area reserved fallibly: the memory a fill takes is one
    // area's worth whatever the number of variations (patches written before the record are unused
    // until it is, so a failure part-way leaves nothing shown)
    for (k, img) in images.iter().take(count).enumerate() {
        let layer = records::area_layer(&item.base, &item.plan, &item.keep_out, item.turn, item.neutral, img, provider)?;
        let path = input.dir.join(fill.file_name(k as u32));
        genfill::write_patch(&path, &layer)?;
        cache.forget(&path);
    }
    // the record that lets it be restored whatever happens to its spot (written before it is shown)
    let made = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    genfill::write_record(&input.dir.join(genfill::record_name(&item.id)), &Record { fill: fill.clone(), made })?;
    let mut warnings = Vec::new();
    if item.plan.scale < 0.95 {
        warnings.push(format!(
            "generated at {:.0} % of the photo's resolution: the filled area is softer than the rest (paint a smaller area for a sharper fill)",
            item.plan.scale * 100.0
        ));
    }
    Ok(Generated { fill, warnings })
}

/// The record of generation `id`, as `input` makes it.
fn sent_record(input: &BuildInput, id: &str, sent: (usize, usize), kind: records::Kind) -> records::Sent {
    records::Sent {
        version: 1,
        id: id.to_string(),
        width: input.file.0,
        height: input.file.1,
        file_size: input.file.2,
        provider: input.provider.info().id.to_string(),
        prompt: input.prompt.clone(),
        variations: input.n,
        key_hint: hint(&input.key),
        mock: input.endpoint.is_mock(),
        sent,
        kind,
        reserved: Vec::new(),
    }
}

/// The pictures each request of a generation of `n` variations asks for.
fn asked(p: Provider, intent: Intent, n: u32) -> u32 {
    if lcc_genfill::cloud::requests_for(p, n, intent == Intent::Erase) == 1 { n } else { 1 }
}

/// Write down what an area is about to be sent for. Nothing is posted when this fails.
fn record_area(input: &BuildInput, item: &AreaItem) -> Result<records::Writer, String> {
    let kind = records::Kind::Area {
        stroke: item.stroke,
        spot: Box::new(item.spot.clone()),
        plan: Box::new(item.plan.clone()),
        gain: item.neutral.gain,
        turn: item.turn,
        on: input.footings.iter().find(|(k, _)| *k == item.stroke).map(|(_, on)| *on),
    };
    let reference = records::area_reference(&item.base, &item.keep_out)?;
    records::start(&input.dir, &sent_record(input, &item.id, item.plan.tile.send, kind), &reference).map_err(|e| format!("{e}: nothing was sent"))?;
    Ok(records::Writer::new(&input.dir, &item.id, asked(input.provider, input.intent, input.n)))
}

/// Post one request of a plan (the only call of [`lcc_genfill::cloud::post_generation`]).
fn post(
    input: &BuildInput,
    request: &Request,
    journal: Option<&records::Writer>,
    may_post: &dyn Fn() -> bool,
    cancel: &AtomicBool,
    progress: &dyn Fn(u32, u32),
) -> Outcome {
    if input.provider.is_local() {
        // nothing is sent: Cancel stops it at once
        return match lcc_genfill::local::generate(request, cancel, progress) {
            Ok(images) => Outcome { images, error: None },
            Err(e) => Outcome { error: Some(e), ..Outcome::default() },
        };
    }
    // Cancel means send nothing more: a request not fully sent is broken off (`abort_unsent`), and what was sent is
    // waited for, so the wait for a reply is never cancelled
    let never = AtomicBool::new(false);
    let ctl = Control { cancel: &never, stall: STALL, deadline: DEADLINE, journal: journal.map(|j| j as &dyn Journal) };
    let stopping = || cancel.load(Ordering::Relaxed);
    let posting = Posting { models: &input.models, may_post, stopping: &stopping, abort_unsent: cancel };
    lcc_genfill::cloud::post_generation(input.provider, &input.key, &input.endpoint, request, &ctl, &posting)
}

/// Send a plan's areas in order, publishing each as it is done.
fn run_areas(job: &Arc<Job>, plan: &SendPlan, cache: &PatchCache, may_post: &dyn Fn() -> bool, progress: &dyn Fn(u32, u32)) {
    let Items::Areas(items) = &plan.items else { return };
    let input = &plan.input;
    let total = plan.view.totals.requests;
    let mut done = 0;
    progress(0, total);
    let mut rest = items.iter();
    for item in rest.by_ref() {
        if job.cancel.load(Ordering::Relaxed) || lock(&job.run.end).why.is_some() {
            lock(&job.run.end).not_sent.push((item.index, item.stroke));
            break;
        }
        *lock(&job.area) = (item.index, item.stroke);
        let journal = match (!input.provider.is_local()).then(|| record_area(input, item)).transpose() {
            Ok(j) => j,
            Err(e) => {
                lock(&job.run.end).why.get_or_insert(e);
                lock(&job.run.end).not_sent.push((item.index, item.stroke));
                break;
            }
        };
        let out = post(input, &item.request, journal.as_ref(), may_post, &job.cancel, progress);
        let got = !out.images.is_empty();
        let error = out.error.as_ref().filter(|e| **e != GenError::Cancelled);
        let broken = journal.as_ref().and_then(records::Writer::broken);
        // (the person was told an earlier request for this area may have been billed and sent again: that warning has
        // done its work once this one has left)
        if journal.is_some() && (got || records::read(&input.dir, &item.id).is_some()) {
            records::supersede_earlier(&input.dir, &item.id, Some(item.stroke));
        }
        if !got && error.is_none() && out.error.is_some() {
            // stopped before anything of this area was sent
            lock(&job.run.end).not_sent.push((item.index, item.stroke));
            break;
        }
        // (a service's result is applied from what is on disk, as a fetched one is)
        // (a result not all saved, a full disk say, is applied from what arrived, if that can be written)
        let size = records::turned(item.plan.tile.send, item.turn);
        let unsaved = broken.is_some() && got && out.images.iter().all(|i| (i.width, i.height) == size);
        let from_memory = unsaved.then(|| finish_local(input, item, &out.images, cache).ok()).flatten();
        let outcome = match &journal {
            _ if from_memory.is_some() => {
                records::applied_from_memory(&input.dir, &item.id);
                from_memory.ok_or_else(String::new)
            }
            Some(_) => records::apply_area(&input.dir, &item.id, false, cache).and_then(|a| match a {
                Some(a) => Ok(Generated { fill: a.fill, warnings: a.warnings }),
                None => Err(broken.clone().or_else(|| error.map(ToString::to_string)).unwrap_or_else(|| "the provider sent no image".into())),
            }),
            None if got => finish_local(input, item, &out.images, cache),
            None => Err(error.map_or_else(|| "the model made no image".to_string(), ToString::to_string)),
        };
        let owed = journal.is_some() && records::read(&input.dir, &item.id).is_some_and(|g| g.recoverable());
        // (stopped before its first request: nothing of it is on record)
        records::tidy(&input.dir, &item.id);
        let outcome = outcome.map(|mut g| {
            g.warnings.extend(error.map(ToString::to_string));
            if g.fill.variants < input.n && !owed {
                g.warnings.push(format!("{} of the {} images asked for arrived; nothing was sent again", g.fill.variants, input.n));
            }
            // a fall back to another model is said in plain words
            g.warnings.extend(lcc_genfill::cloud::take_model_note());
            g
        });
        if let Some(e) = error.filter(|e| stops_run(e)) {
            lock(&job.run.end).why.get_or_insert_with(|| e.to_string());
        }
        // a result that could not be kept stops the run: the next paid ones could not be either
        if let Some(e) = broken.or_else(|| outcome.as_ref().err().filter(|_| got).cloned()) {
            lock(&job.run.end).why.get_or_insert(e);
        }
        lock(&job.run.done).push_back(AreaDone { index: item.index, stroke: item.stroke, spot: item.spot.clone(), outcome, owed, recovered: None });
        done += lcc_genfill::cloud::requests_for(input.provider, input.n, input.intent == Intent::Erase);
        progress(done.min(total), total);
    }
    lock(&job.run.end).not_sent.extend(rest.map(|i| (i.index, i.stroke)));
}

/// Ask the service of generation `id` for every result it accepted and has not delivered. Reads only: nothing is sent
/// or billed. What could not be fetched, in words.
fn fetch_pending(rec: &Recovery, id: &str, cancel: &AtomicBool) -> Vec<String> {
    let Some(g) = records::read(&rec.dir, id) else { return Vec::new() };
    let Some(sent) = &g.sent else { return vec!["its record is damaged".into()] };
    let mut errors = Vec::new();
    for (slot, r) in g.fetchable() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let access = rec.access.iter().find(|(p, _)| *p == sent.provider).map(|(_, a)| a);
        let (provider, key, at) = match (Provider::parse(&sent.provider), access) {
            (Ok(p), Some(Ok((key, at)))) => (p, key, at),
            (Err(e), _) => {
                errors.push(e);
                break;
            }
            (_, Some(Err(e))) => {
                errors.push(e.clone());
                break;
            }
            (_, None) => {
                errors.push("no access to its service".into());
                break;
            }
        };
        // another account's key cannot have it
        if hint(key) != sent.key_hint {
            errors.push(format!("fetching this needs the key ending {}", sent.key_hint));
            break;
        }
        let Some(addresses) = &r.addresses else { continue };
        let journal = records::Writer::new(&rec.dir, id, r.asked);
        let ctl = Control { cancel, stall: STALL, deadline: DEADLINE, journal: Some(&journal) };
        let on_record = Accepted { addresses, asked: r.asked, age: r.age() };
        let out = lcc_genfill::cloud::fetch_result(provider, key, at, slot, &on_record, &ctl);
        errors.extend(journal.broken());
        errors.extend(out.error.map(|e| e.to_string()));
    }
    records::tidy(&rec.dir, id);
    errors
}

/// Fetch and apply the areas on record.
fn run_recover(job: &Arc<Job>, rec: &Recovery, cache: &PatchCache, progress: &dyn Fn(u32, u32)) {
    let total = u32::try_from(rec.areas.iter().map(|(.., ids)| ids.len()).sum::<usize>()).unwrap_or(u32::MAX);
    let mut done = 0;
    progress(0, total);
    for (index, stroke, ids) in &rec.areas {
        for id in ids {
            if job.cancel.load(Ordering::Relaxed) {
                return;
            }
            *lock(&job.area) = (*index, *stroke);
            let mut errors = fetch_pending(rec, id, &job.cancel);
            let applied = records::apply_area(&rec.dir, id, rec.resize, cache);
            let owed = records::read(&rec.dir, id).is_some_and(|g| g.recoverable());
            let (spot, outcome) = match applied {
                Ok(Some(mut a)) => {
                    a.warnings.extend(errors);
                    if a.fill.variants < a.asked && !owed {
                        a.warnings.push(format!("{} of the {} images asked for arrived; nothing was sent again", a.fill.variants, a.asked));
                    }
                    (a.spot, Ok(Generated { fill: a.fill, warnings: a.warnings }))
                }
                Ok(None) => {
                    if errors.is_empty() {
                        errors.push("the service has nothing to fetch for it".into());
                    }
                    (Spot::default(), Err(errors.join("; ")))
                }
                Err(e) => {
                    errors.push(e);
                    (Spot::default(), Err(errors.join("; ")))
                }
            };
            lock(&job.run.done).push_back(AreaDone { index: *index, stroke: *stroke, spot, outcome, owed, recovered: Some(id.clone()) });
            done += 1;
            progress(done, total);
        }
    }
}

/// What an approved Fill Edges made.
pub(crate) struct EdgeResult {
    pub layer: PatchLayer,
    pub id: String,
    pub provider: String,
    pub prompt: String,
    /// The photo's folder and the generation on record in it, to be taken off once the fill is kept.
    pub record: Option<(PathBuf, String)>,
}

/// Run a Fill Edges send: post its one request (or fetch the one on record) and make the patch.
pub(crate) fn post_edges(send: EdgeSend, cancel: &AtomicBool) -> Result<EdgeResult, String> {
    let plan = match send {
        Outgoing::Approved(a) => *a.plan,
        Outgoing::Local(input) => *Approved::local(build(*input, cancel)?)?.plan,
        Outgoing::Recover(rec) => return recover_edges(&rec, cancel),
    };
    let input = &plan.input;
    let Items::Edges(item) = &plan.items else { return Err("this send is not a Fill Edges".into()) };
    let provider = input.provider.info().id;
    let may_post = || !cancel.load(Ordering::Relaxed);
    if input.provider.is_local() {
        let out = post(input, &item.request, None, &may_post, cancel, &|_, _| {});
        let Some(img) = out.images.first() else {
            return Err(out.error.map_or_else(|| "the model made no image".to_string(), |e| e.to_string()));
        };
        let layer = crate::expand::edge_finish(&item.prepared, img, provider)?;
        return Ok(EdgeResult { layer, id: item.id.clone(), provider: provider.to_string(), prompt: input.prompt.clone(), record: None });
    }
    let kind = records::Kind::Edges { meta: Box::new(item.prepared.meta()) };
    records::start(&input.dir, &sent_record(input, &item.id, item.prepared.send, kind), &item.prepared.reference()?)
        .map_err(|e| format!("{e}: nothing was sent"))?;
    let journal = records::Writer::new(&input.dir, &item.id, 1);
    let out = post(input, &item.request, Some(&journal), &may_post, cancel, &|_, _| {});
    if !out.images.is_empty() || records::read(&input.dir, &item.id).is_some() {
        records::supersede_earlier(&input.dir, &item.id, None);
    }
    records::tidy(&input.dir, &item.id);
    let why = journal.broken().or_else(|| out.error.as_ref().map(ToString::to_string)).unwrap_or_else(|| "the provider sent no image".into());
    // (a picture that could not be saved is used as it arrived)
    let arrived = journal.broken().and_then(|_| out.images.into_iter().find(|i| (i.width, i.height) == item.prepared.send));
    let picture = match arrived {
        Some(img) => Some(img),
        None => records::edge_picture(&input.dir, &item.id, false)?.map(|(_, _, img)| img),
    };
    match picture {
        Some(img) => {
            let layer = crate::expand::edge_finish(&item.prepared, &img, provider)?;
            let record = Some((input.dir.clone(), item.id.clone()));
            Ok(EdgeResult { layer, id: item.id.clone(), provider: provider.to_string(), prompt: input.prompt.clone(), record })
        }
        None if records::read(&input.dir, &item.id).is_some_and(|g| g.recoverable()) => Err(format!("{why}. {FETCHABLE_EDGES}")),
        None => Err(why),
    }
}

/// The Fill Edges result on record, fetched and made into its patch.
fn recover_edges(rec: &Recovery, cancel: &AtomicBool) -> Result<EdgeResult, String> {
    let id = rec.edges.as_deref().ok_or("nothing is on record")?;
    let errors = fetch_pending(rec, id, cancel);
    let Some((meta, sent, img)) = records::edge_picture(&rec.dir, id, rec.resize)? else {
        return Err(if errors.is_empty() { "the service has nothing to fetch for it".to_string() } else { errors.join("; ") });
    };
    let prepared = crate::expand::EdgePrepared::restore(&meta, |len| records::reference(&rec.dir, id, len))?;
    let layer = crate::expand::edge_finish(&prepared, &img, &sent.provider)?;
    let record = Some((rec.dir.clone(), id.to_string()));
    Ok(EdgeResult { layer, id: id.to_string(), provider: sent.provider, prompt: sent.prompt, record })
}

impl Session {
    /// What generating `wanted` comes to, from the photo's size alone (nothing is read or sent): what the panel shows,
    /// computed as a plan's totals are.
    pub fn genfill_estimate(&self, wanted: &Wanted) -> Result<Totals, String> {
        let provider = Provider::parse(&wanted.provider)?;
        let intent = Intent::of(wanted.fill, &wanted.prompt);
        let p = self.catalog.photo(wanted.photo).ok_or("no such photo")?;
        let (w, h) = (p.width as usize, p.height as usize);
        let lens = crate::media::render_lens(p);
        let mut tally = Tally::new();
        match &wanted.job {
            WantedJob::Edges => {
                let rect = crate::expand::fill_area(&p.develop, lens, w, h).ok_or(crate::expand::NOTHING_TO_FILL)?;
                let (send, _) = crate::expand::edge_send_size(provider, rect);
                tally.add(provider, intent, send, 1);
            }
            WantedJob::Areas(areas) => {
                let n = wanted.results();
                let lim = Limits::for_provider(provider);
                let mut planned = 0;
                for (index, stroke) in areas {
                    let Some((_, spot)) = find_spot(&p.develop.spots, *index, *stroke) else { continue };
                    match genfill::plan(spot, &p.develop, lens, w, h, lim) {
                        Ok(plan) => {
                            planned += 1;
                            tally.add(provider, intent, plan.tile.send, n);
                        }
                        Err(e) if planned == 0 => return Err(e),
                        // (named when the send is planned)
                        Err(_) => {}
                    }
                }
                if planned == 0 {
                    return Err("no such spot".into());
                }
            }
        }
        Ok(tally.finish())
    }

    /// A hash of everything that changes what a send of `wanted` uploads: the file, the spots and the fills they show,
    /// the edge fill, crop, rotation, lens and geometry settings and the process version. The fills of the areas being
    /// sent are left out: the send itself adds them.
    pub fn genfill_basis(&self, wanted: &Wanted) -> Option<u64> {
        let own: Vec<u64> = match &wanted.job {
            WantedJob::Areas(a) => a.iter().map(|(_, k)| *k).collect(),
            WantedJob::Edges => Vec::new(),
        };
        self.genfill_basis_without(wanted.photo, &own)
    }

    fn genfill_basis_without(&self, photo: PhotoId, own: &[u64]) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        let p = self.catalog.photo(photo)?;
        let d = &p.develop;
        let spots: Vec<Spot> = d
            .spots
            .iter()
            .map(|s| {
                let mut s = s.clone();
                if own.contains(&s.stroke_key()) {
                    s.generated = None;
                }
                s
            })
            .collect();
        let settings = (&d.process, &d.orientation, &d.crop, &d.geometry, &d.optics, &d.edge_fill, &spots);
        let bytes = serde_json::to_vec(&(&p.source, p.file_size, p.width, p.height, settings)).ok()?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut h);
        // (and the file itself, which may be written over in place)
        if let lcc_catalog::Source::File { path } = &p.source {
            std::fs::metadata(path).ok().and_then(|m| m.modified().ok()).hash(&mut h);
        }
        Some(h.finish())
    }

    /// Check `wanted` and take what building its plan needs. An error here reads, sends and shows nothing.
    fn genfill_build_input(&mut self, wanted: &Wanted) -> Result<BuildInput, String> {
        let provider = Provider::parse(&wanted.provider)?;
        let intent = Intent::of(wanted.fill, &wanted.prompt);
        if intent == Intent::Fill && wanted.prompt.trim().is_empty() && wanted.job != WantedJob::Edges {
            return Err("Generative Fill needs a prompt: write what to add inside the selection".into());
        }
        let prompt = genfill::effective_prompt(&wanted.prompt);
        if prompt.chars().count() > 1000 {
            return Err("the prompt is too long (at most 1000 characters)".into());
        }
        let p = self.catalog.photo(wanted.photo).ok_or("no such photo")?.clone();
        let spots = match &wanted.job {
            WantedJob::Edges => {
                let lens = crate::media::render_lens(&p);
                let none = p.width >= 2 && p.height >= 2 && crate::expand::fill_area(&p.develop, lens, p.width as usize, p.height as usize).is_none();
                if !p.develop.crop.extend || none {
                    return Err(crate::expand::NOTHING_TO_FILL.into());
                }
                Vec::new()
            }
            WantedJob::Areas(areas) => {
                let spots: Vec<(usize, u64, Spot)> = areas
                    .iter()
                    .filter_map(|(index, stroke)| find_spot(&p.develop.spots, *index, *stroke).map(|(i, s)| (i, *stroke, s.clone())))
                    .collect();
                let first = spots.first().ok_or("no such spot")?;
                if first.2.points.is_empty() {
                    return Err("the spot has no area".into());
                }
                spots
            }
        };
        let (key, key_source) = if provider.is_local() {
            (self.genfill.credentials(provider)?, KeySource::None)
        } else {
            match self.genfill.keys.get(provider) {
                Ok(Some(found)) => found,
                Ok(None) => return Err(GenError::NoKey.to_string()),
                // (a key that is set up but unusable is said as it is: another one is never used in its place)
                Err(problem) => return Err(problem.to_string()),
            }
        };
        let endpoint = self.genfill.endpoint(provider)?;
        // an area too large for one request is refused here, before any activity (the plan is made again on the
        // full-size photo)
        if p.width >= 16 && p.height >= 16 {
            self.genfill_estimate(wanted)?;
        }
        let n = wanted.results();
        let on_record = records::read_all(&self.genfill_dir(wanted.photo));
        // (a result waiting for a file that has since changed, or that could not be fetched, is not had by this send:
        // its area would be paid for again)
        let lost = |g: &records::Generation| g.recoverable() && (!self.genfill_same_file(wanted.photo, g) || self.genfill.send.stuck.contains(&g.id));
        let maybe_billed = on_record.iter().filter(|g| (g.maybe_billed() || lost(g)) && is_for(g, wanted)).count();
        let footings = spots.iter().filter_map(|(_, stroke, spot)| Some((*stroke, self.genfill_footing(wanted.photo, spot)?))).collect();
        let restorable = self.genfill_restorable(wanted.photo, &spots);
        let basis = self.genfill_basis(wanted).ok_or("no such photo")?;
        Ok(BuildInput {
            wanted: wanted.clone(),
            provider,
            intent,
            prompt: prompt.trim().to_string(),
            n,
            settings: p.develop.clone(),
            source: self.media.source_ref_uncached(&p, crate::media::SourceLevel::Full),
            header: crate::media::source_info(&p),
            patches: self.genfill_store(&p),
            spots,
            dir: self.genfill_dir(wanted.photo),
            library: self.library_generation,
            basis,
            key,
            key_source,
            endpoint,
            models: lcc_genfill::cloud::models_for(provider, intent),
            restorable,
            file: (p.width, p.height, p.file_size),
            footings,
            open: u32::try_from(on_record.len()).unwrap_or(u32::MAX),
            maybe_billed: u32::try_from(maybe_billed).unwrap_or(u32::MAX),
        })
    }

    /// Saved fills made for these areas that no spot shows: restoring one costs nothing.
    fn genfill_restorable(&self, photo: PhotoId, spots: &[(usize, u64, Spot)]) -> Vec<String> {
        if spots.is_empty() {
            return Vec::new();
        }
        let dir = self.genfill_dir(photo);
        self.genfill_results(photo)
            .into_iter()
            .filter(|f| !f.shown)
            .filter(|f| {
                genfill::read_record(&dir.join(genfill::record_name(&f.id))).is_some_and(|r| spots.iter().any(|(_, k, _)| *k == r.fill.stroke))
            })
            .map(|f| f.id)
            .collect()
    }

    /// Plan sending `wanted` to its service, for the person to look at. Sends nothing. In the app it is built in the
    /// background ([`Self::genfill_plan_poll`] says when it is there); elsewhere it is there on return.
    pub fn genfill_plan_start(&mut self, wanted: Wanted) -> Result<(), String> {
        if self.genfill.running() || self.edge_fill.running() {
            return Err("a generative fill is already running; wait for it or cancel it".into());
        }
        self.genfill_plan_drop();
        // what a service already made for these areas is fetched first, for nothing: then there may be nothing to send
        if !Provider::parse(&wanted.provider)?.is_local()
            && let Some(rec) = self.genfill_recovery(wanted.photo, |g| {
                is_for(g, &wanted) && !self.genfill.send.stuck.contains(&g.id) && self.genfill_same_place(wanted.photo, g)
            })?
        {
            return self.genfill_recover(wanted, rec);
        }
        let input = self.genfill_build_input(&wanted)?;
        let cancel = Arc::new(AtomicBool::new(false));
        let planning = Arc::new(Planning { cancel: cancel.clone(), result: Mutex::new(None) });
        let guard = self.activity.start("genfillPlan", "Preparing what to send", Cancel::Flag(cancel.clone()));
        let into = planning.clone();
        let body = move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| build(input, &cancel)))
                .unwrap_or_else(|_| Err("preparing the send stopped unexpectedly".into()));
            *lock(&into.result) = Some(r);
        };
        self.genfill.send.planning = Some(planning);
        if self.genfill.background {
            std::thread::Builder::new()
                .name("genfill plan".into())
                .spawn(move || {
                    let _guard = guard;
                    body();
                })
                .map_err(|e| {
                    self.genfill.send.planning = None;
                    format!("could not prepare the send: {e}")
                })?;
        } else {
            body();
            drop(guard);
        }
        Ok(())
    }

    /// Whether a send is being planned.
    pub fn genfill_planning(&self) -> bool {
        self.genfill.send.planning.is_some()
    }

    /// Once, when planning ends: the plan is ready to look at, or why it could not be made. A cancelled one ends
    /// without a word.
    pub fn genfill_plan_poll(&mut self) -> Option<Result<(), String>> {
        let planning = self.genfill.send.planning.clone()?;
        let result = lock(&planning.result).take()?;
        self.genfill.send.planning = None;
        match result {
            _ if planning.cancel.load(Ordering::Relaxed) => None,
            Ok(plan) => {
                self.genfill.send.ready = Some(Box::new(plan));
                Some(Ok(()))
            }
            Err(e) => Some(Err(e)),
        }
    }

    /// The planned send waiting for its press.
    pub fn genfill_plan_view(&self) -> Option<PlanView> {
        self.genfill.send.ready.as_ref().map(|p| p.view.clone())
    }

    /// Picture `i` of the planned send, as it is sent: `(width, height, rgb8, mask)`.
    pub fn genfill_plan_picture(&self, i: usize) -> Option<(usize, usize, &[u8], &[u8])> {
        let r = self.genfill.send.ready.as_ref()?.request(i)?;
        Some((r.width, r.height, &r.rgb, &r.mask))
    }

    /// Forget the planned send, and stop building one.
    pub fn genfill_plan_drop(&mut self) {
        if let Some(p) = self.genfill.send.planning.take() {
            p.cancel.store(true, Ordering::Relaxed);
        }
        self.genfill.send.ready = None;
    }

    /// The press on Send for plan `id` (only [`super::send_by_user`] calls this): check that everything is still as
    /// shown, then start.
    pub(super) fn genfill_send_approved(&mut self, id: &str) -> Result<(), String> {
        let ready = self.genfill.send.ready.as_ref().filter(|p| p.view.id == id);
        let plan = ready.ok_or("this send is not waiting any more: choose it again")?;
        if self.genfill.running() || self.edge_fill.running() {
            return Err("a generative fill is already running; wait for it or cancel it".into());
        }
        let provider = plan.input.provider;
        let stale = if expired(plan.made, web_time::Instant::now()) {
            Some("this was prepared more than 15 minutes ago: look again".to_string())
        } else if plan.input.library != self.library_generation || self.genfill_basis(&plan.input.wanted) != Some(plan.input.basis) {
            Some(CHANGED.to_string())
        } else if !matches!(self.genfill.keys.get(provider), Ok(Some((k, _))) if k == plan.input.key) {
            Some("the API key changed: look again".to_string())
        } else {
            None
        };
        if let Some(why) = stale {
            self.genfill.send.ready = None;
            return Err(why);
        }
        // the first send to a service records that its terms were accepted
        if !self.genfill.consented(provider.info().id) {
            self.genfill_consent(provider.info().id, true)?;
        }
        let plan = self.genfill.send.ready.take().ok_or("this send is not waiting any more: choose it again")?;
        let edges = matches!(plan.items, Items::Edges(_));
        let photo = plan.input.wanted.photo;
        let approved = Approved { plan };
        if edges {
            let to = (!provider.is_local()).then(|| provider.info().id.to_string());
            self.edge_fill_send(photo, Outgoing::Approved(approved), to).map(|_| ())
        } else {
            let wanted = approved.plan.input.wanted.clone();
            self.genfill_start(wanted, Outgoing::Approved(approved)).map(|_| ())
        }
    }

    /// Generate on this computer: no plan to look at and no press, since nothing leaves it. In the app it runs in the
    /// background and returns `None`; elsewhere it waits.
    pub fn genfill_run_local(&mut self, wanted: Wanted) -> Result<Option<Generated>, String> {
        if !Provider::parse(&wanted.provider)?.is_local() {
            return Err(NEEDS_PRESS.into());
        }
        if self.genfill.running() || self.edge_fill.running() {
            return Err("a generative fill is already running; wait for it or cancel it".into());
        }
        let input = self.genfill_build_input(&wanted)?;
        self.genfill_start(wanted, Outgoing::Local(Box::new(input)))
    }

    /// Fill Edges with the model on this computer, as [`Self::genfill_run_local`] does for areas. A service is refused.
    pub(crate) fn genfill_edges_local(&mut self, photo: PhotoId, provider: &str, prompt: &str) -> Result<Option<lcc_develop::EdgeFill>, String> {
        let provider = if provider.is_empty() { lcc_genfill::cloud::DEFAULT } else { Provider::parse(provider)? };
        if !provider.is_local() {
            return Err(NEEDS_PRESS.into());
        }
        if self.genfill.running() || self.edge_fill.running() {
            return Err("a generative fill is already running; wait for it or cancel it".into());
        }
        let wanted = Wanted {
            photo,
            job: WantedJob::Edges,
            provider: provider.info().id.to_string(),
            prompt: prompt.to_string(),
            fill: !prompt.trim().is_empty(),
            variations: 1,
        };
        let input = self.genfill_build_input(&wanted)?;
        self.edge_fill_send(photo, Outgoing::Local(Box::new(input)), None)
    }

    /// Start a run over areas.
    fn genfill_start(&mut self, wanted: Wanted, send: Outgoing) -> Result<Option<Generated>, String> {
        let WantedJob::Areas(areas) = &wanted.job else { return Err("this send is not for areas".into()) };
        if self.genfill.job.is_some() {
            return Err("a generative fill is still being put on its photo; try again in a moment".into());
        }
        let provider = Provider::parse(&wanted.provider)?;
        let first = areas.first().copied().ok_or("no such spot")?;
        let (library, check, planned) = match &send {
            Outgoing::Approved(a) => {
                let p = &a.plan;
                let own = areas.iter().map(|(_, k)| *k).collect();
                let fills = match &p.items {
                    Items::Areas(items) => items
                        .iter()
                        .map(|i| {
                            (i.stroke, i.spot.generated.as_ref().map(|g| g.generations().into_iter().map(|g| g.id).collect()).unwrap_or_default())
                        })
                        .collect(),
                    Items::Edges(_) => Vec::new(),
                };
                let check = (!provider.is_local()).then(|| Check { basis: p.input.basis, own, fills, key: p.input.key.clone() });
                (p.input.library, check, p.view.totals.areas)
            }
            Outgoing::Local(input) => (input.library, None, u32::try_from(input.spots.len()).unwrap_or(u32::MAX)),
            Outgoing::Recover(rec) => (rec.library, None, u32::try_from(rec.areas.len()).unwrap_or(u32::MAX)),
        };
        let recovery = matches!(send, Outgoing::Recover(_));
        let cancel = Arc::new(AtomicBool::new(false));
        let job = Arc::new(Job {
            photo: wanted.photo,
            provider: provider.info().id.to_string(),
            area: Mutex::new(first),
            state: Mutex::new(JobState::Running { done: 0, total: 0 }),
            cancel: cancel.clone(),
            run: Run {
                wanted,
                library,
                recovery,
                check,
                areas: planned,
                left: Mutex::default(),
                gate: Mutex::new(Gate::Idle),
                turned: Condvar::new(),
                done: Mutex::default(),
                end: Mutex::default(),
                fetchable: AtomicBool::new(false),
                applied: Mutex::default(),
                failed: Mutex::default(),
            },
        });
        // a run on this computer has its own kind: quitting loses nothing paid for
        // (quitting during a fetch loses nothing: the record stays)
        let kind = if provider.is_local() {
            "genfillLocal"
        } else if recovery {
            "genfillFetch"
        } else {
            "genfill"
        };
        let guard = self.activity.start(kind, if recovery { "Fetching results" } else { "Generating fill" }, Cancel::Flag(cancel));
        guard.detail(provider.info().name);
        let handle = guard.handle();
        let cache = self.genfill.cache.clone();
        let background = self.genfill.background;
        let j = job.clone();
        let body = move || {
            let progress = |d: u32, t: u32| {
                handle.progress(u64::from(d), u64::from(t));
                j.set(JobState::Running { done: d, total: t });
            };
            // in the app the session answers before each request; where the call waits, nothing can change meanwhile
            let may_post = || if background { j.ask() } else { !j.cancel.load(Ordering::Relaxed) };
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let plan = match send {
                    Outgoing::Approved(a) => *a.plan,
                    Outgoing::Local(input) => *Approved::local(build(*input, &j.cancel)?)?.plan,
                    Outgoing::Recover(rec) => {
                        run_recover(&j, &rec, &cache, &progress);
                        // areas with nothing on record are still to be sent
                        let on_record = |k: u64| rec.areas.iter().any(|(_, s, _)| *s == k);
                        if let WantedJob::Areas(areas) = &j.run.wanted.job {
                            lock(&j.run.end).not_sent.extend(areas.iter().filter(|(_, k)| !on_record(*k)));
                        }
                        return Ok(());
                    }
                };
                *lock(&j.run.left) = (plan.view.totals.left_out, plan.view.skipped.clone());
                run_areas(&j, &plan, &cache, &may_post, &progress);
                Ok::<(), String>(())
            }))
            .unwrap_or_else(|_| Err("the generative fill stopped unexpectedly".into()));
            if let Err(e) = ran {
                lock(&j.run.end).why.get_or_insert(e);
            }
            j.set(if j.cancel.load(Ordering::Relaxed) { JobState::Cancelled } else { JobState::Done });
        };
        self.genfill.failed.clear();
        self.genfill.retry = None;
        self.genfill.last = None;
        self.genfill.job = Some(job);
        if background {
            std::thread::Builder::new()
                .name("genfill".into())
                .spawn(move || {
                    let _guard = guard;
                    body();
                })
                .map_err(|e| {
                    self.genfill.job = None;
                    format!("could not start the generative fill: {e}")
                })?;
            return Ok(None);
        }
        body();
        drop(guard);
        match self.genfill_poll() {
            Some(Err(e)) => Err(e),
            Some(Ok(g)) => Ok(Some(g)),
            None => Err("the generative fill ended without a result".into()),
        }
    }

    /// Answer a run waiting to send its next request. The app calls this from its logic pass, which runs while the
    /// window is hidden; [`Self::genfill_poll`] does it too.
    pub fn genfill_answer_waiting(&mut self) {
        if let Some(job) = self.genfill.job.clone() {
            self.genfill_answer(&job);
        }
    }

    /// Put finished areas on the photo, answer a run waiting to send its next request, and report the run when it
    /// ends. Cheap when nothing is running: the app calls it every frame.
    pub fn genfill_poll(&mut self) -> Option<Result<Generated, String>> {
        let job = self.genfill.job.clone()?;
        let running = matches!(job.state(), JobState::Running { .. });
        // (areas first: the question is asked of the photo as it is with their fills on it)
        self.genfill_apply_done(&job);
        if running {
            self.genfill_answer(&job);
            return None;
        }
        let out = self.genfill_outcome(&job);
        self.genfill.job = None;
        self.genfill.last = Some(out.clone());
        Some(out)
    }

    fn genfill_answer(&mut self, job: &Arc<Job>) {
        if job.cancel.load(Ordering::Relaxed) || *lock(&job.run.gate) != Gate::Asking {
            return;
        }
        let verdict = match self.genfill_may_send(job) {
            Ok(()) => Gate::Open,
            Err(why) => Gate::Shut(why),
        };
        *lock(&job.run.gate) = verdict;
        job.run.turned.notify_all();
    }

    /// Whether the run's next request may go: everything still as approved.
    fn genfill_may_send(&self, job: &Job) -> Result<(), String> {
        let Some(check) = &job.run.check else { return Ok(()) };
        if job.run.library != self.library_generation {
            return Err("another catalog was opened".into());
        }
        if self.genfill_basis_without(job.photo, &check.own) != Some(check.basis) {
            return Err("the photo changed".into());
        }
        // (the basis leaves out the fills this run puts on its own areas; the area about to be sent must have
        // no generation it did not have)
        let (index, stroke) = *lock(&job.area);
        if check.fills.iter().any(|(k, then)| *k == stroke && self.genfill_given_a_fill(job.photo, index, stroke, then)) {
            return Err("an area was given a fill meanwhile".into());
        }
        let provider = Provider::parse(&job.provider)?;
        if !self.genfill.consented(&job.provider) {
            return Err("consent was withdrawn".into());
        }
        if !matches!(self.genfill.keys.get(provider), Ok(Some((k, _))) if k == check.key) {
            return Err("the API key changed".into());
        }
        Ok(())
    }

    fn genfill_apply_done(&mut self, job: &Job) {
        loop {
            let Some(done) = lock(&job.run.done).pop_front() else { return };
            let same_library = job.run.library == self.library_generation;
            let owed = done.owed;
            match done.outcome {
                Ok(mut g) if same_library => match if done.recovered.is_some() {
                    self.genfill_land(job.photo, done.index, done.stroke, &done.spot, &g.fill)
                } else {
                    self.genfill_apply(job.photo, done.index, done.stroke, &done.spot, &g.fill)
                } {
                    Ok(note) => {
                        g.warnings.extend(note);
                        if owed {
                            // part of it arrived: the rest is fetched by a retry
                            lock(&job.run.failed).push((done.index, done.stroke, format!("{}. {FETCHABLE}", g.warnings.join("; "))));
                        }
                        lock(&job.run.applied).push(g);
                    }
                    Err(e) => lock(&job.run.failed).push((done.index, done.stroke, e)),
                },
                // (the files are in that catalog's folder: nothing is ever put on another one's photo)
                Ok(_) => lock(&job.run.failed).push((
                    done.index,
                    done.stroke,
                    "another catalog was opened: the fill is saved in the one it was made for".into(),
                )),
                Err(mut e) => {
                    if let Some(id) = done.recovered.filter(|_| !job.cancel.load(Ordering::Relaxed)) {
                        self.genfill.send.stuck.insert(id);
                        if owed {
                            e = format!("{e}. {STILL_LISTED}");
                        }
                    } else if owed {
                        job.run.fetchable.store(true, Ordering::Relaxed);
                    }
                    lock(&job.run.failed).push((done.index, done.stroke, e));
                }
            }
        }
    }

    /// What a finished run says, and what is left to try again.
    fn genfill_outcome(&mut self, job: &Job) -> Result<Generated, String> {
        let applied = std::mem::take(&mut *lock(&job.run.applied));
        let failed = std::mem::take(&mut *lock(&job.run.failed));
        let end = std::mem::take(&mut *lock(&job.run.end));
        let cancelled = job.cancel.load(Ordering::Relaxed);
        let left: Vec<(usize, u64)> = failed.iter().map(|(i, k, _)| (*i, *k)).chain(end.not_sent.iter().copied()).collect();
        if !left.is_empty() && job.run.library == self.library_generation {
            self.genfill.failed = failed.iter().map(|(_, k, e)| (*k, e.clone())).collect();
            // (an area not sent: as it was when the send was planned, so that a fill it was given meanwhile keeps it out)
            let planned = |k: u64| {
                let check = job.run.check.as_ref().filter(|_| end.not_sent.iter().any(|(_, s)| *s == k))?;
                check.fills.iter().find(|(s, _)| *s == k).map(|(_, ids)| ids.clone())
            };
            let fills = left.iter().map(|(i, k)| planned(*k).unwrap_or_else(|| self.genfill_fill_ids(job.photo, *i, *k))).collect();
            self.genfill.retry = Some((Wanted { job: WantedJob::Areas(left), ..job.run.wanted.clone() }, fills));
        }
        let not_sent = end.not_sent.len();
        let areas = |n: usize| format!("{n} area{}", if n == 1 { "" } else { "s" });
        // what happened to the run is said first (a toast shows one line), then every area's own warnings
        let (left_out, skipped) = lock(&job.run.left).clone();
        let more = (left_out > 0)
            .then(|| format!("{} more to send: select an area without a fill, then press Generate or Remove", areas(left_out as usize)));
        let areas_said: Vec<String> = applied.iter().flat_map(|g| g.warnings.clone()).collect();
        let mut warnings: Vec<String> = Vec::new();
        if let Some(why) = end.why.clone().filter(|w| !areas_said.iter().any(|a| a.contains(w.as_str()))) {
            warnings.push(format!("stopped: {why}"));
        }
        warnings.extend(more.clone());
        warnings.extend(skipped.iter().map(|why| format!("left out: {why}")));
        let last = applied.into_iter().next_back();
        // (fetching sends nothing: areas it had nothing for are not a failure)
        if failed.is_empty() && (not_sent == 0 || ((cancelled || job.run.recovery) && end.why.is_none())) {
            let Some(mut g) = last else {
                return Err(if cancelled {
                    "cancelled".into()
                } else {
                    end.why.unwrap_or_else(|| "the generative fill ended without a result".into())
                });
            };
            if not_sent > 0 && cancelled {
                warnings.insert(0, format!("cancelled: {} not sent", areas(not_sent)));
            } else if not_sent > 0 {
                warnings.insert(0, format!("only what was already made was fetched: {} still to send", areas(not_sent)));
            }
            warnings.extend(areas_said);
            warnings.dedup();
            g.warnings = warnings;
            return Ok(g);
        }
        // every reason, each once
        let mut whys: Vec<&str> = Vec::new();
        for (_, _, e) in &failed {
            if !whys.contains(&e.as_str()) {
                whys.push(e);
            }
        }
        let whys = whys.join("; ");
        let mut message = match failed.first() {
            // one area asked for, and it failed: say just why
            Some(_) if job.run.areas <= 1 => whys,
            Some(_) => format!("{} could not be generated: {whys}", areas(failed.len())),
            None => end.why.clone().unwrap_or_else(|| "the run stopped".into()),
        };
        if not_sent > 0 && job.run.areas > 1 {
            let why = end.why.filter(|_| !failed.is_empty()).map(|w| format!(" ({w})")).unwrap_or_default();
            message = format!("{message}{}{}: {} not sent", if failed.is_empty() { "" } else { "; " }, why, areas(not_sent));
        }
        if !message.contains(FETCHABLE) && job.run.fetchable.load(Ordering::Relaxed) {
            message = format!("{message}. {FETCHABLE}");
        }
        if let Some(more) = more {
            message = format!("{message}; {more}");
        }
        Err(message)
    }
}

/// Whether generation `g` is of something `wanted` would send.
fn is_for(g: &records::Generation, wanted: &Wanted) -> bool {
    match &wanted.job {
        WantedJob::Edges => g.edges(),
        WantedJob::Areas(areas) => g.stroke().is_some_and(|k| areas.iter().any(|(_, s)| *s == k)),
    }
}

impl Session {
    /// Whether `g` was cut from the photo's file as it is now.
    fn genfill_same_file(&self, photo: PhotoId, g: &records::Generation) -> bool {
        let p = self.catalog.photo(photo);
        p.zip(g.sent.as_ref()).is_some_and(|(p, s)| (s.width, s.height, s.file_size) == (p.width, p.height, p.file_size))
    }

    /// Where on the file `spot` is: the box its dabs cover and the widest of them (source px), from what is known
    /// without decoding. `None` when it has no area there.
    fn genfill_footing(&self, photo: PhotoId, spot: &Spot) -> Option<[f64; 5]> {
        let p = self.catalog.photo(photo)?;
        let lens = crate::media::source_info(p).lens;
        let lim = Limits::for_provider(Provider::Bfl);
        let plan = genfill::plan(spot, &p.develop, lens.as_ref(), p.width as usize, p.height as usize, lim).ok()?;
        Some(plan.dabs.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN, 0.0], |[x0, y0, x1, y1, r], &(x, y, d)| {
            [x0.min(x), y0.min(y), x1.max(x), y1.max(y), r.max(d)]
        }))
    }

    /// Whether `g`'s stroke is still on the pixels of the file its result was made for. Corrected for the lens since, it
    /// is not, and what is waiting is not what the person is asking for now (it stays on record, to be fetched by hand).
    fn genfill_same_place(&self, photo: PhotoId, g: &records::Generation) -> bool {
        let Some(records::Sent { kind: records::Kind::Area { stroke, on: Some(then), .. }, .. }) = &g.sent else { return true };
        let spots = self.catalog.photo(photo).map(|p| &p.develop.spots);
        let now = spots.and_then(|s| s.iter().find(|s| s.stroke_key() == *stroke)).and_then(|s| self.genfill_footing(photo, s));
        now.is_none_or(|now| now.iter().zip(then).all(|(a, b)| (a - b).abs() <= 2.0))
    }

    /// What fetching and applying the photo's results on record takes, of those `pick` picks; `None` when there is
    /// nothing to have.
    fn genfill_recovery(&self, photo: PhotoId, pick: impl Fn(&records::Generation) -> bool) -> Result<Option<Recovery>, String> {
        let dir = self.genfill_dir(photo);
        let found: Vec<records::Generation> =
            records::read_all(&dir).into_iter().filter(|g| g.recoverable() && pick(g) && self.genfill_same_file(photo, g)).collect();
        if found.is_empty() {
            return Ok(None);
        }
        let spots = self.catalog.photo(photo).map(|p| p.develop.spots.clone()).unwrap_or_default();
        let mut areas: Vec<(usize, u64, Vec<String>)> = Vec::new();
        let mut access: Vec<(String, Result<(String, Endpoint), String>)> = Vec::new();
        let mut edges = None;
        for g in &found {
            let Some(sent) = &g.sent else { continue };
            if !access.iter().any(|(p, _)| *p == sent.provider) {
                let got = Provider::parse(&sent.provider).and_then(|p| {
                    let key = match self.genfill.keys.get(p) {
                        Ok(Some((key, _))) => key,
                        Ok(None) => return Err(GenError::NoKey.to_string()),
                        Err(problem) => return Err(problem.to_string()),
                    };
                    Ok((key, self.genfill.endpoint(p)?))
                });
                access.push((sent.provider.clone(), got));
            }
            match g.stroke() {
                Some(stroke) => match areas.iter_mut().find(|(_, k, _)| *k == stroke) {
                    Some((.., ids)) => ids.push(g.id.clone()),
                    None => {
                        let index = spots.iter().position(|s| s.stroke_key() == stroke).unwrap_or(usize::MAX);
                        areas.push((index, stroke, vec![g.id.clone()]));
                    }
                },
                None => edges = Some(g.id.clone()),
            }
        }
        Ok(Some(Recovery { library: self.library_generation, dir, resize: false, areas, edges, access }))
    }

    /// A fetch of `generation` got nothing: the next press does not stop at it.
    pub(crate) fn genfill_fetch_failed(&mut self, generation: &str) {
        self.genfill.send.stuck.insert(generation.to_string());
    }

    /// Start fetching `rec` for `wanted`: Fill Edges as an edge fill, areas as a run that posts nothing.
    fn genfill_recover(&mut self, wanted: Wanted, mut rec: Recovery) -> Result<(), String> {
        if self.genfill.running() || self.edge_fill.running() {
            return Err("a generative fill is already running; wait for it or cancel it".into());
        }
        // (it writes into the folder a backup is copying)
        if self.backup.is_some() {
            return Err("a backup of the catalog is being made; fetching can run when it is finished".into());
        }
        if rec.areas.is_empty() {
            let provider = rec.access.first().map(|(p, _)| p.clone());
            return self.edge_fill_send(wanted.photo, Outgoing::Recover(Box::new(rec)), provider).map(|_| ());
        }
        rec.edges = None;
        self.genfill_start(wanted, Outgoing::Recover(Box::new(rec))).map(|_| ())
    }

    /// Fetch and apply what is on record of `photo`'s fills (all of them, or `generation` alone): free, nothing of the
    /// photo is sent. `resize` uses a picture of another size than was asked for.
    pub fn genfill_fetch(&mut self, photo: PhotoId, generation: Option<&str>, resize: bool) -> Result<(), String> {
        let pick = |g: &records::Generation| generation.is_none_or(|id| g.id == id);
        let mut rec = self.genfill_recovery(photo, pick)?.ok_or("nothing is on record to fetch or apply")?;
        rec.resize = resize;
        let provider = rec.access.first().map(|(p, _)| p.clone()).ok_or("nothing is on record to fetch or apply")?;
        // (areas first; the edges on a second press)
        let job = if rec.areas.is_empty() { WantedJob::Edges } else { WantedJob::Areas(rec.areas.iter().map(|(i, k, _)| (*i, *k)).collect()) };
        let wanted = Wanted { photo, job, provider, prompt: String::new(), fill: false, variations: 1 };
        self.genfill_recover(wanted, rec)
    }

    /// The photo's fills with requests still on record, oldest first. Reads only.
    pub fn genfill_on_record(&self, photo: PhotoId) -> Vec<OnRecord> {
        records::read_all(&self.genfill_dir(photo))
            .into_iter()
            .map(|g| OnRecord {
                fetchable: g.fetchable().next().is_some() && self.genfill_same_file(photo, &g),
                ready: g.ready() && self.genfill_same_file(photo, &g),
                maybe_billed: g.maybe_billed(),
                edges: g.edges(),
                time: g.time(),
                provider: g.sent.as_ref().map(|s| s.provider.clone()).unwrap_or_default(),
                prompt: g.sent.as_ref().map(|s| s.prompt.clone()).unwrap_or_default(),
                key_hint: g.sent.as_ref().map(|s| s.key_hint.clone()).unwrap_or_default(),
                failure: g.slots.values().find_map(|r| r.failure.clone()),
                id: g.id,
            })
            .collect()
    }

    /// The person chose to throw away what is on record of `generation` ([`super::dismiss_by_user`]).
    pub(super) fn genfill_dismiss(&mut self, photo: PhotoId, generation: &str) -> Result<(), String> {
        if self.genfill.running() || self.edge_fill.running() {
            return Err("a generative fill is running; wait for it or cancel it".into());
        }
        records::remove(&self.genfill_dir(photo), generation);
        Ok(())
    }
}

/// Whether the run is waiting for the session's answer (tests).
#[cfg(test)]
pub(super) fn asking(job: &Job) -> bool {
    *lock(&job.run.gate) == Gate::Asking
}

/// The spot a send is for: at `index` if its stroke is `stroke`, else wherever that stroke went.
fn find_spot(spots: &[Spot], index: usize, stroke: u64) -> Option<(usize, &Spot)> {
    spots
        .get(index)
        .filter(|s| s.stroke_key() == stroke)
        .map(|s| (index, s))
        .or_else(|| spots.iter().enumerate().find(|(_, s)| s.stroke_key() == stroke && s.mode == SpotMode::Generate))
}
