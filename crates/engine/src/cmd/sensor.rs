//! Camera sensor maps and Remove Dust: commands to look at, build, extend and clear a camera body's hot-pixel and
//! dust maps (`crate::sensor_maps`), calibrate from dark frames, see what a photo's decode corrected, and remove the
//! dust of a photo or a selection (`spot.findDust`, `crate::dust_map`). Builds over the library and batch Remove
//! Dust run on a worker thread with a row in the activity stack; `dust.pump` (called every frame by the app) applies
//! finished Remove Dust results as develop edits.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use lcc_catalog::{PhotoId, Source};
use lcc_develop::DevelopSettings;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, f64_or, has_active, str_param};
use crate::activity::{Cancel, TaskGuard};
use crate::dust_map::{self, PhotoContext, PhotoDust};
use crate::media::RenderJob;
use crate::sensor_maps::{self, PhotoSensor, PixelOutcome, Refusal, Shot};
use crate::{FrameRefusal, Result, Session};

/// [`SensorJob::what`] of a batch Remove Dust (the job's `what` on the wire): the Remove panel's pump and the engine's own
/// "apply the spots when done" step both name the job by this, not by a copy of the text.
pub const REMOVE_DUST_JOB: &str = "removeDust";

/// A map build or batch Remove Dust in the background.
#[derive(Default)]
pub struct SensorJob {
    /// `pixels` (hot pixel map), `dust` (dust map) or [`REMOVE_DUST_JOB`] (`removeDust`).
    pub what: &'static str,
    pub total: usize,
    pub done: AtomicUsize,
    pub failed: AtomicUsize,
    pub cancel: Arc<AtomicBool>,
    pub finished: AtomicBool,
    /// Bodies the photos came from.
    pub bodies: Mutex<BTreeSet<String>>,
    /// `[photoId, why]` of photos that couldn't be read.
    pub errors: Mutex<Vec<Value>>,
    /// Bodies whose dust map a photo of the run could not use or add to, and why ([`dust_map::MapUse`]).
    pub map_issues: Mutex<std::collections::BTreeMap<String, dust_map::MapUse>>,
    /// Hot pixel map builds: photos the maps counted now and before, and the ones they refused by reason
    /// ([`sensor_maps::Refusal`]; a photo is in exactly one of these).
    pub counted: AtomicUsize,
    pub already_counted: AtomicUsize,
    pub refused: Mutex<BTreeMap<Refusal, usize>>,
    /// Remove Dust results waiting to be applied (`dust.pump`): photo, spots, replace the earlier auto-dust spots.
    pending: Mutex<Vec<(PhotoId, PhotoDust)>>,
    replace: bool,
    /// Remove Dust: photos changed and spots added so far.
    pub applied: AtomicUsize,
    pub added: AtomicUsize,
}

impl SensorJob {
    pub fn json(&self) -> Value {
        json!({
            "what": self.what,
            "total": self.total,
            "done": self.done.load(Ordering::Relaxed),
            "failed": self.failed.load(Ordering::Relaxed),
            "running": !self.finished.load(Ordering::Relaxed),
            "cancelled": self.cancel.load(Ordering::Relaxed),
            "bodies": self.bodies.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect::<Vec<_>>(),
            "errors": self.errors.lock().unwrap_or_else(PoisonError::into_inner).iter().take(20).cloned().collect::<Vec<_>>(),
            "applied": self.applied.load(Ordering::Relaxed),
            "added": self.added.load(Ordering::Relaxed),
            "counted": self.counted.load(Ordering::Relaxed),
            "alreadyCounted": self.already_counted.load(Ordering::Relaxed),
            "refused": self.refused_counts().iter().map(|(why, n)| (why.key().to_string(), json!(n))).collect::<serde_json::Map<_, _>>(),
            "refusedNotes": self.refused_counts().iter().map(|(why, n)| format!("{n} photo(s) not added to the map, they have {}", why.note())).collect::<Vec<_>>(),
            "mapIssues": self
                .map_issues
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .map(|(body, why)| json!({"body": body, "map": why, "note": why.note()}))
                .collect::<Vec<_>>(),
        })
    }

    fn refused_counts(&self) -> BTreeMap<Refusal, usize> {
        self.refused.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Count what the maps did with one photo.
    fn note_outcome(&self, outcome: PixelOutcome) {
        match outcome {
            PixelOutcome::Counted { .. } => {
                self.counted.fetch_add(1, Ordering::Relaxed);
            }
            PixelOutcome::AlreadyCounted => {
                self.already_counted.fetch_add(1, Ordering::Relaxed);
            }
            PixelOutcome::Refused(why) => *self.refused.lock().unwrap_or_else(PoisonError::into_inner).entry(why).or_default() += 1,
        }
    }

    /// Remember that body `body`'s dust map could not serve a photo of the run (when [`dust_map::MapUse::note`] has something to say).
    fn note_map(&self, body: &Option<String>, map: dust_map::MapUse) {
        if let (Some(b), Some(_)) = (body, map.note()) {
            self.map_issues.lock().unwrap_or_else(PoisonError::into_inner).insert(b.clone(), map);
        }
    }

    fn fail(&self, id: PhotoId, why: impl Into<String>) {
        self.failed.fetch_add(1, Ordering::Relaxed);
        let mut e = self.errors.lock().unwrap_or_else(PoisonError::into_inner);
        if e.len() < 200 {
            e.push(json!([id.0, why.into()]));
        }
    }

    /// Photos left out before the run (`dust_items`): counted as failed and as done, so the row still reaches its total.
    fn left_out(&self, left_out: Vec<(PhotoId, String)>) {
        for (id, why) in left_out {
            self.fail(id, why);
            self.done.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn step(&self, task: &TaskGuard) {
        let done = self.done.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        task.progress(done as u64, self.total as u64);
    }

    fn running(&self) -> bool {
        !self.finished.load(Ordering::Relaxed)
    }
}

/// The photos a build or a batch covers: `ids`, else the selection (more than one), else every photo in view.
fn photos(s: &mut Session, p: &Value) -> Result<Vec<PhotoId>> {
    if p.get("ids").is_some() || p.get("id").is_some() || s.selection.ids.len() > 1 { s.targets(p) } else { Ok(s.visible_cloned()) }
}

/// A body named in `p` (`body`), else the active photo's.
fn body_param(s: &Session, p: &Value) -> Option<String> {
    str_param(p, "body").map(str::to_string).or_else(|| s.active().and_then(|id| photo_body(s, id)))
}

/// The body of photo `id`: known from its decode, else read from its file (serial), else its file name.
pub fn photo_body(s: &Session, id: PhotoId) -> Option<String> {
    let p = s.catalog.photo(id)?;
    let Source::File { path } = &p.source else { return None };
    if let Some(b) = sensor_maps::body_of_path(path) {
        return Some(b);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let serial = crate::bounded_read::read_media(path).ok().and_then(|b| lcc_raw::probe_info(&b).ok()).and_then(|i| i.metadata.serial_number);
        let b = sensor_maps::body_key(serial.as_deref(), Some(&p.file_name));
        if let Some(b) = &b {
            sensor_maps::remember_path(path, b);
        }
        b
    }
    #[cfg(target_arch = "wasm32")]
    {
        sensor_maps::body_key(None, Some(&p.file_name))
    }
}

/// The capture facts of a catalogued photo (for its dust).
fn shot_of_photo(p: &lcc_catalog::Photo) -> Shot {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in crate::media::content_key(p).bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    Shot { fingerprint: h, captured: p.captured.clone(), exposure: None, iso: p.meta.iso, f_number: p.meta.aperture }
}

fn status(what: &str, s: &Session, p: &Value) -> Result<Value> {
    let all = str_param(p, "body") == Some("all");
    let bodies: Vec<String> = if all { sensor_maps::bodies() } else { body_param(s, p).into_iter().collect() };
    let maps: Vec<Value> = bodies
        .iter()
        .map(|b| match sensor_maps::get(b) {
            Some(m) => {
                let mut v = m.summary();
                if what == "pixels" && p.get("list").and_then(Value::as_bool).unwrap_or(false) {
                    v["list"] = json!(m.pixels.iter().filter(|e| e.confirmed).take(2000).map(|e| json!({"x": e.x, "y": e.y, "s": e.s, "kind": e.kind, "hits": e.hits, "first": e.first, "last": e.last, "source": e.source})).collect::<Vec<_>>());
                }
                if what == "dust" && p.get("list").and_then(Value::as_bool).unwrap_or(false) {
                    v["list"] = json!(m.dust.iter().take(500).map(|d| json!({"x": d.x, "y": d.y, "confirmed": d.confirmed, "windows": d.windows, "apertures": d.apertures})).collect::<Vec<_>>());
                }
                v
            }
            None => json!({"body": b, "label": sensor_maps::body_label(b), "photos": 0}),
        })
        .collect();
    let job = s.sensor_job.as_ref().map(|j| j.json());
    Ok(json!({"bodies": maps, "folder": sensor_maps::dir().map(|d| d.to_string_lossy().into_owned()), "job": job}))
}

/// The worker's lanes and the gate: `work` per item, at most `lanes` at once, until cancelled.
fn run_lanes<T: Send>(items: Vec<T>, lanes: usize, job: &SensorJob, work: impl Fn(T) + Sync) {
    let queue = Mutex::new(items.into_iter());
    let lane = || {
        loop {
            if job.cancel.load(Ordering::Relaxed) {
                break;
            }
            let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some(item) = next else { break };
            crate::memory::in_background(|| work(item));
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::scope(|sc| {
        for k in 1..lanes.max(1) {
            if std::thread::Builder::new().name(format!("sensor-map-{k}")).spawn_scoped(sc, lane).is_err() {
                break;
            }
        }
        lane();
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = lanes;
        lane();
    }
}

/// Start `run` on a worker thread holding the activity row (or run it here with `wait`).
fn start(
    s: &mut Session,
    c: &str,
    job: Arc<SensorJob>,
    label: &str,
    wait: bool,
    run: impl FnOnce(&SensorJob, &TaskGuard) + Send + 'static,
) -> Result<Value> {
    if s.sensor_job.as_ref().is_some_and(|j| j.running()) {
        return Err(bad(c, "a camera sensor map build or Remove Dust is already running"));
    }
    s.sensor_job = Some(job.clone());
    let task = s.activity.start("sensorMaps", label, Cancel::Flag(job.cancel.clone()));
    task.progress(0, job.total as u64);
    let body = move |job: Arc<SensorJob>, task: TaskGuard| {
        let r = crate::guard::catch("camera sensor maps", || run(&job, &task));
        if r.is_err() {
            job.errors.lock().unwrap_or_else(PoisonError::into_inner).push(json!([0, "the build stopped on an internal error"]));
        }
        sensor_maps::flush();
        job.finished.store(true, Ordering::Relaxed);
        drop(task);
    };
    if wait || cfg!(target_arch = "wasm32") {
        body(job.clone(), task);
        if job.what == REMOVE_DUST_JOB {
            apply_pending(s);
        }
        return Ok(job.json());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let j = job.clone();
        std::thread::Builder::new()
            .name("lc-sensor-maps".into())
            .spawn(move || body(j, task))
            .map_err(|e| bad(c, format!("could not start: {e}")))?;
    }
    Ok(job.json())
}

/// Lets the lanes of a build decide things in the order of the job's list although they decode in parallel: a lane
/// reads and detects freely, then waits until every photo before its own has been handled. What the maps learn, and
/// which place on the sensor an unplaced map takes, is then a function of the list (oldest capture first), not of which
/// lane happened to finish first.
struct Turnstile {
    state: Mutex<TurnState>,
    changed: Condvar,
}

#[derive(Default)]
struct TurnState {
    /// Every item before this one is finished.
    floor: usize,
    /// Finished items at or after the floor.
    done: BTreeSet<usize>,
}

impl Turnstile {
    fn new() -> Turnstile {
        Turnstile { state: Mutex::new(TurnState::default()), changed: Condvar::new() }
    }

    /// The ticket of item `index`: dropping it (however the item ended, a panic included) lets the later ones through.
    fn ticket(&self, index: usize) -> Ticket<'_> {
        Ticket { turnstile: self, index }
    }
}

struct Ticket<'a> {
    turnstile: &'a Turnstile,
    index: usize,
}

impl Ticket<'_> {
    /// Wait until every item before this one is finished.
    fn wait_for_turn(&self) {
        let mut st = self.turnstile.state.lock().unwrap_or_else(PoisonError::into_inner);
        while st.floor < self.index {
            st = self.turnstile.changed.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        let mut guard = self.turnstile.state.lock().unwrap_or_else(PoisonError::into_inner);
        let st = &mut *guard;
        st.done.insert(self.index);
        while st.done.remove(&st.floor) {
            st.floor += 1;
        }
        drop(guard);
        self.turnstile.changed.notify_all();
    }
}

/// `camera.pixelMap.rebuild` / `learn`: decode the raws and record their pixel candidates per body.
fn pixel_build(s: &mut Session, p: &Value, rebuild: bool) -> Result<Value> {
    let c = if rebuild { "camera.pixelMap.rebuild" } else { "camera.pixelMap.learn" };
    let only = str_param(p, "body").map(str::to_string);
    let clear = rebuild && p.get("clear").and_then(Value::as_bool).unwrap_or(true);
    let mut items: Vec<(PhotoId, String, Option<String>)> = photos(s, p)?
        .into_iter()
        .filter_map(|id| {
            let ph = s.catalog.photo(id)?;
            let Source::File { path } = &ph.source else { return None };
            ph.develops_raw().then(|| (id, path.clone(), ph.captured.clone()))
        })
        .collect();
    items.sort_by(|a, b| a.2.cmp(&b.2));
    if items.is_empty() {
        return Err(bad(c, "no raw photos to read (select some, or show the folder or collection that holds them)"));
    }
    let job = Arc::new(SensorJob { what: "pixels", total: items.len(), ..Default::default() });
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    start(s, c, job, "Mapping hot pixels", wait, move |job, task| {
        let cleared = Mutex::new(HashSet::<String>::new());
        let turnstile = Turnstile::new();
        let lanes = (std::thread::available_parallelism().map_or(2, |n| n.get()) / 4).clamp(1, 3);
        run_lanes(items.into_iter().enumerate().collect(), lanes, job, |(index, (id, path, _))| {
            let ticket = turnstile.ticket(index);
            let read = read_candidates(&path, only.as_deref());
            // (decoding is done in parallel; the maps are written in the list's order)
            ticket.wait_for_turn();
            let learnt = read.and_then(|c| c.map(|c| commit_candidates(c, clear, &cleared)).transpose());
            match learnt {
                Ok(Some((body, outcome))) => {
                    job.note_outcome(outcome);
                    if outcome.is_taken() {
                        job.bodies.lock().unwrap_or_else(PoisonError::into_inner).insert(body);
                    }
                }
                Ok(None) => {}
                Err(e) => job.fail(id, e),
            }
            drop(ticket);
            job.step(task);
        });
    })
}

/// One decoded photo as a body's map would take it.
struct Candidates {
    body: String,
    photo: PhotoSensor,
    shot: Shot,
    found: lcc_raw::defects::Detection,
}

/// Decode one raw and look for its candidates; `Ok(None)`: not the body asked for (or no body).
fn read_candidates(path: &str, only: Option<&str>) -> std::result::Result<Option<Candidates>, String> {
    use lcc_raw::defects::{Thresholds, detect};
    let len = std::fs::metadata(path).map(|m| usize::try_from(m.len()).unwrap_or(usize::MAX)).map_err(|e| format!("{path}: {e}"))?;
    let _permit = crate::memory::work_gate().acquire(len.saturating_mul(3));
    let bytes = crate::bounded_read::read_media(path).map_err(|e| format!("{path}: {e}"))?;
    let raw = crate::raw_decoder::decode(&bytes).map_err(|e| e.to_string())?;
    let photo = PhotoSensor::of_file(&raw, &bytes);
    drop(bytes);
    let name = std::path::Path::new(path).file_name().and_then(|n| n.to_str());
    let Some(body) = sensor_maps::body_key(raw.metadata.serial_number.as_deref(), name) else { return Ok(None) };
    sensor_maps::remember_path(path, &body);
    if only.is_some_and(|o| o != body) {
        return Ok(None);
    }
    let found = detect(&raw, &Thresholds::LEARN);
    let shot = crate::files::shot_of(&raw);
    drop(raw);
    crate::memory::release();
    Ok(Some(Candidates { body, photo, shot, found }))
}

/// Offer one photo to its body's map (the first photo of a rebuilt body clears it first, which also forgets its place
/// on the sensor: a rebuild decides it again from the photos it is rebuilt from, the first that teaches the map in the
/// job's order). What the map did with it is the outcome (`Refused`: not counted, and why).
fn commit_candidates(c: Candidates, clear: bool, cleared: &Mutex<HashSet<String>>) -> std::result::Result<(String, PixelOutcome), String> {
    if clear && cleared.lock().unwrap_or_else(PoisonError::into_inner).insert(c.body.clone()) {
        sensor_maps::clear(&c.body, true, false)?;
    }
    let outcome = sensor_maps::learn_pixels_from(&c.body, &c.photo, || c.shot.clone(), &c.found.defects, c.found.overflow);
    Ok((c.body, outcome))
}

/// One photo's dust analysis to run off the UI thread: its render job and what the catalog says about it.
struct DustItem {
    id: PhotoId,
    job: RenderJob,
    shot: Shot,
    /// The render's geometry (uncropped, with its flips and its lens and perspective correction): where positions on it
    /// lie on the photo ([`PhotoContext::frame`]).
    frame: Option<lcc_pipeline::geometry::Frame>,
}

/// The render jobs of `ids` for dust analysis (uncropped, geometry only: [`dust_map::analysis_settings`]), oldest first,
/// and the photos left out with why (`[photo, reason]`, the shape of [`SensorJob::errors`]): one whose render's frame
/// cannot be drawn here ([`Session::analysis_frame`]: an automatic Upright not analysed yet, so positions read off its
/// render could not be placed on the photo, and would be learnt into the body's map wrong) and one that cannot be rendered.
fn dust_items(s: &mut Session, ids: &[PhotoId]) -> (Vec<DustItem>, Vec<(PhotoId, String)>) {
    let mut items: Vec<(Option<String>, DustItem)> = Vec::new();
    let mut left_out = Vec::new();
    for &id in ids {
        let Some(ph) = s.catalog.photo(id).cloned() else {
            left_out.push((id, FrameRefusal::NoPhoto.to_string()));
            continue;
        };
        let settings = dust_map::analysis_settings(&s.develop_of(id).unwrap_or_default());
        let frame = match s.analysis_frame(id, &settings) {
            Ok(f) => f,
            Err(why) => {
                left_out.push((id, why.to_string()));
                continue;
            }
        };
        let Some(job) = s.preview_job(id, dust_map::EDGE, dust_map::EDGE, false, &settings) else {
            left_out.push((id, "the photo cannot be rendered".to_string()));
            continue;
        };
        items.push((ph.captured.clone(), DustItem { id, job, shot: shot_of_photo(&ph), frame: Some(frame) }));
    }
    items.sort_by(|a, b| a.0.cmp(&b.0));
    (items.into_iter().map(|(_, i)| i).collect(), left_out)
}

/// Render and analyse one photo. `Err` when it can't be rendered.
fn analyse_item(
    item: DustItem,
    sensitivity: f32,
    use_map: bool,
    learn: bool,
    only: Option<&str>,
) -> std::result::Result<(PhotoId, PhotoDust, Option<String>), String> {
    let from_cache = match &item.job.source {
        crate::media::SourceRef::Loaded(d) => d.info.as_ref().and_then(|i| i.pixels.clone()),
        _ => None,
    };
    let r = item.job.run();
    let img = r.rendered?.image;
    let pixels = from_cache.or_else(|| r.loaded.as_ref().and_then(|d| d.info.as_ref()).and_then(|i| i.pixels.clone()));
    let ctx = match &pixels {
        Some(px) => PhotoContext {
            body: px.body.clone(),
            model: px.model.clone(),
            sensor: px.sensor,
            place: crate::sensor_maps::Place::from_parts(px.origin, px.unplaced),
            exif: px.orientation,
            developed: px.developed,
            shot: item.shot,
            frame: item.frame,
        },
        None => PhotoContext { shot: item.shot, frame: item.frame, ..Default::default() },
    };
    let body = ctx.body.clone();
    let learn = learn && only.is_none_or(|o| body.as_deref() == Some(o));
    Ok((item.id, dust_map::analyse(&img, &ctx, sensitivity, use_map, learn), body))
}

/// Remove Dust over several photos in the background (or here with `wait`): the results wait for `dust.pump`.
fn remove_dust_batch(s: &mut Session, p: &Value, ids: Vec<PhotoId>) -> Result<Value> {
    let c = "spot.findDust";
    let (items, left_out) = dust_items(s, &ids);
    let sensitivity = f64_or(p, "sensitivity", 50.0) as f32;
    let use_map = p.get("useMap").and_then(Value::as_bool).unwrap_or(true);
    let replace = p.get("replace").and_then(Value::as_bool).unwrap_or(true);
    let job = Arc::new(SensorJob { what: REMOVE_DUST_JOB, total: items.len() + left_out.len(), replace, ..Default::default() });
    job.left_out(left_out);
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    start(s, c, job, "Removing dust", wait, move |job, task| {
        for item in items {
            if job.cancel.load(Ordering::Relaxed) {
                break;
            }
            let id = item.id;
            match crate::memory::in_background(|| analyse_item(item, sensitivity, use_map, true, None)) {
                Ok((id, dust, body)) => {
                    job.note_map(&body, dust.map);
                    if let Some(b) = body {
                        job.bodies.lock().unwrap_or_else(PoisonError::into_inner).insert(b);
                    }
                    job.pending.lock().unwrap_or_else(PoisonError::into_inner).push((id, dust));
                }
                Err(e) => job.fail(id, e),
            }
            job.step(task);
        }
    })
}

/// After an import with Settings → Import → Remove dust on import: Remove Dust on the new raws, in the background.
/// Nothing when another build or Remove Dust is running (the import is never held up or failed by it).
pub fn remove_dust_after_import(s: &mut Session, ids: Vec<PhotoId>) {
    if ids.is_empty() {
        return;
    }
    if let Err(e) = remove_dust_batch(s, &json!({}), ids) {
        log::info!("remove dust on import: {e}");
    }
}

/// Put finished Remove Dust results on their photos (one undo step each). Returns how many photos changed.
fn apply_pending(s: &mut Session) -> usize {
    let Some(job) = s.sensor_job.clone() else { return 0 };
    let ready: Vec<(PhotoId, PhotoDust)> = std::mem::take(&mut *job.pending.lock().unwrap_or_else(PoisonError::into_inner));
    let mut n = 0;
    for (id, dust) in ready {
        if s.catalog.photo(id).is_none() {
            continue;
        }
        if apply_dust(s, id, &dust, job.replace).is_ok_and(|changed| changed) {
            n += 1;
            job.applied.fetch_add(1, Ordering::Relaxed);
            job.added.fetch_add(dust.spots.len(), Ordering::Relaxed);
        }
    }
    n
}

/// Replace photo `id`'s auto-dust spots with `dust`'s (one undo step). `Ok(false)`: nothing changed.
fn apply_dust(s: &mut Session, id: PhotoId, dust: &PhotoDust, replace: bool) -> Result<bool> {
    let current = s.develop_of(id).unwrap_or_default();
    let mut dd: DevelopSettings = if replace { dust_map::without_auto_dust(&current) } else { (*current).clone() };
    dd.spots.extend(dust.spots.iter().cloned());
    if dd == *current {
        return Ok(false);
    }
    s.set_develop(id, dd, "Remove Dust")?;
    Ok(true)
}

fn spot_json(sp: &lcc_develop::Spot) -> Value {
    let at = sp.points.first().copied().unwrap_or(lcc_geom::Point::new(0.0, 0.0));
    json!({
        "x": at.x,
        "y": at.y,
        "size": sp.size,
        "mode": sp.mode,
        "confirmed": sp.auto.is_some_and(|a| a.confirmed),
        "confidence": sp.auto.map_or(0.0, |a| a.confidence),
    })
}

/// `spot.findDust` (Remove Dust): the active photo here and now; a selection (or `ids`) in the background.
fn find_dust(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "spot.findDust";
    let ids =
        if p.get("ids").is_some() || p.get("id").is_some() || s.selection.ids.len() > 1 { s.targets(p)? } else { s.active().into_iter().collect() };
    if ids.len() > 1 {
        return remove_dust_batch(s, p, ids);
    }
    let id = *ids.first().ok_or_else(|| bad(c, "no active photo"))?;
    let sensitivity = f64_or(p, "sensitivity", 50.0) as f32;
    let use_map = p.get("useMap").and_then(Value::as_bool).unwrap_or(true);
    let replace = p.get("replace").and_then(Value::as_bool).unwrap_or(true);
    let add = p.get("add").and_then(Value::as_bool).unwrap_or(true);
    let (items, left_out) = dust_items(s, &[id]);
    if let Some((_, why)) = left_out.into_iter().next() {
        return Err(bad(c, why));
    }
    let item = items.into_iter().next().ok_or_else(|| bad(c, "no photo"))?;
    let (_, dust, body) = analyse_item(item, sensitivity, use_map, add, None).map_err(|e| bad(c, e))?;
    let out: Vec<Value> = dust.spots.iter().map(spot_json).collect();
    let added = if add && (!dust.spots.is_empty() || replace) && apply_dust(s, id, &dust, replace)? { dust.spots.len() } else { 0 };
    Ok(json!({
        "spots": out,
        "added": added,
        "found": dust.found,
        "confirmed": dust.confirmed,
        "fromMap": dust.from_map,
        "skippedOnDetail": dust.skipped,
        "body": body,
        "learnt": dust.learnt,
        "unplaced": dust.unplaced,
        "map": dust.map,
        "mapNote": dust.map.note(),
        "offPhoto": dust.off_photo,
        "unmeasured": dust.unmeasured,
    }))
}

/// `camera.pixelMap.calibrate`: dark frames → confirmed hot pixels (and the frames' noise figures, kept as JSON). A frame
/// goes through the same checks as a photo ([`sensor_maps::learn_dark_frame`]): a three-sample file, another model or raw
/// size and another crop mode than the body's map are skipped and the frame's entry says which and why; the first frame
/// an unplaced map takes gives it its place, so the frames are taken in the order given.
fn calibrate(_s: &mut Session, p: &Value) -> Result<Value> {
    let c = "camera.pixelMap.calibrate";
    let paths: Vec<String> = match p.get("paths").or_else(|| p.get("path")) {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        Some(Value::String(one)) => vec![one.clone()],
        _ => return Err(bad(c, "give `paths`: raw files shot with the lens cap on")),
    };
    let mut out = Vec::new();
    let mut skipped: BTreeMap<Refusal, usize> = BTreeMap::new();
    for path in paths.iter().take(200) {
        let r = (|| -> std::result::Result<Value, CalibrateStop> {
            let bytes = crate::bounded_read::read_media(path).map_err(|e| CalibrateStop::Failed(format!("{path}: {e}")))?;
            let raw = crate::raw_decoder::decode(&bytes).map_err(|e| CalibrateStop::Failed(e.to_string()))?;
            let photo = PhotoSensor::of_file(&raw, &bytes);
            drop(bytes);
            let df = lcc_raw::darkframe::analyze(&raw).map_err(CalibrateStop::Failed)?;
            let name = std::path::Path::new(path).file_name().and_then(|n| n.to_str());
            let body = match str_param(p, "body") {
                Some(b) => b.to_string(),
                None => sensor_maps::body_key(df.serial.as_deref(), name)
                    .ok_or_else(|| CalibrateStop::Failed("the file names no camera body (no serial number); give `body`".into()))?,
            };
            let n = sensor_maps::learn_dark_frame(&body, &photo, &df).map_err(|e| match e.refusal() {
                Some(why) => CalibrateStop::Skipped(why, e.to_string()),
                None => CalibrateStop::Failed(e.to_string()),
            })?;
            let kept = sensor_maps::save_dark_frame(&body, &df);
            Ok(json!({
                "file": path,
                "body": body,
                "hot": n,
                "origin": photo.place.origin(),
                "iso": df.iso,
                "exposure": df.exposure,
                "offset": df.offset,
                "noise": df.noise,
                "rowNoise": df.row_noise,
                "columnNoise": df.column_noise,
                "saved": kept.ok().map(|p| p.to_string_lossy().into_owned()),
            }))
        })();
        out.push(match r {
            Ok(v) => v,
            Err(CalibrateStop::Failed(e)) => json!({"file": path, "error": e}),
            Err(CalibrateStop::Skipped(why, note)) => {
                *skipped.entry(why).or_default() += 1;
                json!({"file": path, "skipped": why.key(), "reason": note})
            }
        });
    }
    Ok(json!({
        "frames": out,
        "skipped": skipped.iter().map(|(why, n)| (why.key().to_string(), json!(n))).collect::<serde_json::Map<_, _>>(),
    }))
}

/// Why one dark frame added nothing: it could not be read or measured, or the body's map does not take it.
enum CalibrateStop {
    Failed(String),
    Skipped(Refusal, String),
}

/// `photo.pixelDefects`: what decoding photo `id` corrects (reads the file; nothing is changed).
fn pixel_defects(s: &mut Session, p: &Value) -> Result<Value> {
    use lcc_raw::defects::{Thresholds, detect, refine};
    let c = "photo.pixelDefects";
    let id = s.targets(p)?.first().copied().ok_or_else(|| bad(c, "no photo"))?;
    let ph = s.catalog.photo(id).ok_or_else(|| bad(c, "no such photo"))?;
    let Source::File { path } = &ph.source else { return Err(bad(c, "not a file")) };
    let on = ph.develop.sensor.fixes_pixels();
    let bytes = crate::bounded_read::read_media(path).map_err(|e| bad(c, format!("{path}: {e}")))?;
    let raw = crate::raw_decoder::decode(&bytes).map_err(|e| bad(c, e.to_string()))?;
    let body = sensor_maps::body_key(raw.metadata.serial_number.as_deref(), Some(&ph.file_name));
    let found = detect(&raw, &Thresholds::LEARN);
    let strict = refine(&raw, &found, &Thresholds::CORRECT);
    // (what the map gives the photo is decided where decoding decides it: three-sample files and files of another
    // model, size or crop mode get nothing from it, and this says why)
    let photo = PhotoSensor::of_file(&raw, &bytes);
    let (map, refusal) = match body.as_deref().map(|b| sensor_maps::fixes_for_photo_checked(b, &photo)) {
        Some(Ok(fixes)) => (fixes, None),
        Some(Err(why)) => (Default::default(), Some(why.key())),
        None => (Default::default(), None),
    };
    let limit = p.get("limit").and_then(Value::as_u64).unwrap_or(500).min(20_000) as usize;
    Ok(json!({
        "on": on,
        "body": body,
        "origin": photo.place.origin(),
        "fromMap": map.iter().take(limit).map(|f| json!([f.x, f.y, f.s])).collect::<Vec<_>>(),
        "fromMapCount": map.len(),
        "mapRefusal": refusal,
        "found": strict.iter().take(limit).map(|d| json!({"x": d.x, "y": d.y, "s": d.s, "kind": d.kind, "level": d.level})).collect::<Vec<_>>(),
        "candidates": found.defects.len(),
        "noise": found.noise,
        "overflow": found.overflow,
    }))
}

fn clear_map(s: &mut Session, p: &Value, pixels: bool) -> Result<Value> {
    let c = if pixels { "camera.pixelMap.clear" } else { "camera.dustMap.clear" };
    let body = body_param(s, p).ok_or_else(|| bad(c, "give `body` (see camera.pixelMap.status {body: \"all\"})"))?;
    sensor_maps::clear(&body, pixels, !pixels).map_err(|e| bad(c, e))?;
    Ok(json!({"body": body, "cleared": true}))
}

/// `dust.pump`: called every frame by the app; applies finished Remove Dust results.
fn pump(s: &mut Session, _p: &Value) -> Result<Value> {
    let applied = apply_pending(s);
    let job = s.sensor_job.as_ref().map(|j| j.json());
    Ok(json!({"applied": applied, "job": job}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            query "camera.pixelMap.status",
            "Hot Pixel Map",
            [],
            None,
            "{body?: bodyKey | \"all\" (default: the active photo's camera body), list?: bool} → {bodies: [{body, label, model, photos, pixels: {confirmed, candidates, hot, dead, stuck, fromDarkFrames}, dustPhotos, dust, list?}], folder, job}: what the app remembers about a camera body's hot, dead and stuck pixels (bodies: the serial number, else file:XX from the file names)",
            always,
            |s, p| status("pixels", s, p)
        ),
        cmd!(
            query "camera.pixelMap.rebuild",
            "Rebuild Hot Pixel Map",
            ["Photo", "Develop Settings"],
            None,
            "{body?: bodyKey (only that body's photos), ids?: [photoId] (default: the selection, else the photos in view), clear?: bool (true: start the map afresh, forgetting the place on the sensor it was learnt at), wait?: bool} → job {what, total, done, running, bodies, counted, alreadyCounted, refused: {threeSamples?, otherSize?, otherPlace?, tooManyCandidates?: photos}, refusedNotes…}: reads the raws in the background (activity row \"Mapping hot pixels\") in the list's order (oldest capture first), so the first photo the map takes decides its place on the sensor; photos of another crop mode, raw size or model than that, and three-sample files, are not added and are counted; a pixel found in 3 photos from 3 different 5-minute periods is confirmed and fixed on every photo of the body",
            always,
            |s, p| pixel_build(s, p, true)
        ),
        cmd!(
            query "camera.pixelMap.learn",
            "Add Photos to Hot Pixel Map",
            [],
            None,
            "{ids?, body?, wait?} → job: like camera.pixelMap.rebuild without clearing: adds photos to the maps (photos already counted are skipped and counted as alreadyCounted; photos the map cannot take are counted by reason in refused)",
            always,
            |s, p| pixel_build(s, p, false)
        ),
        cmd!(
            query "camera.pixelMap.clear",
            "Clear Hot Pixel Map",
            [],
            None,
            "{body?: bodyKey (default: the active photo's)} → {body, cleared}: forget a camera body's hot pixels",
            always,
            |s, p| clear_map(s, p, true)
        ),
        cmd!(
            query "camera.pixelMap.calibrate",
            "Calibrate from Dark Frames",
            [],
            None,
            "{paths: [file] (raws shot with the lens cap on, at the exposure and ISO you use), body?: bodyKey (default: from each file)} → {frames: [{file, body, hot, origin, iso, exposure, offset, noise, rowNoise, columnNoise, saved} | {file, error} | {file, skipped, reason}], skipped: {reason: count}}: every hot pixel of the frame is confirmed at once; a frame the body's map cannot take (three samples a pixel, another model or raw size, another crop mode than the map's) is skipped with its reason (threeSamples, otherSize, otherPlace, unplacedFrame); the first frame an unplaced map takes gives it its place; the frame's noise figures are kept as JSON (docs/sensor-defects.md)",
            always,
            calibrate
        ),
        cmd!(
            query "camera.dustMap.status",
            "Sensor Dust Map",
            [],
            None,
            "{body?: bodyKey | \"all\", list?: bool} → {bodies: [{…, dust: {confirmed, suggested, windows, stale}, list?: [{x, y, confirmed, windows, apertures}]}], job}: the dust the app remembers per camera body (sensor positions, time windows, size per aperture; `stale`: learnt before the positions were true sensor ones, kept but not used or added to until camera.dustMap.rebuild)",
            always,
            |s, p| status("dust", s, p)
        ),
        cmd!(
            query "camera.dustMap.rebuild",
            "Rebuild Sensor Dust Map",
            ["Photo", "Develop Settings"],
            None,
            "{body?, ids?, clear?: bool (true), sensitivity?: 0..100 (50), wait?} → job: analyses the photos for dust in the background, oldest first (activity row \"Mapping sensor dust\"); a spot in 3 photos over 2 periods is confirmed; the default `clear` also relearns a stale map (see camera.dustMap.status); photos whose automatic Upright is not analysed yet are left out (job errors); mapIssues lists bodies whose map could not be used",
            always,
            |s, p| dust_rebuild(s, p, true)
        ),
        cmd!(
            query "camera.dustMap.learn",
            "Add Photos to Sensor Dust Map",
            [],
            None,
            "{ids?, body?, sensitivity?, wait?} → job: like camera.dustMap.rebuild without clearing",
            always,
            |s, p| dust_rebuild(s, p, false)
        ),
        cmd!(
            query "camera.dustMap.clear",
            "Clear Sensor Dust Map",
            [],
            None,
            "{body?} → {body, cleared}: forget a camera body's dust",
            always,
            |s, p| clear_map(s, p, false)
        ),
        cmd!(
            query "camera.sensorMaps.cancel",
            "Stop Camera Sensor Map Build",
            [],
            None,
            "{} → job: stop the map build or batch Remove Dust (what it did so far is kept)",
            always,
            |s, _| {
                if let Some(j) = &s.sensor_job {
                    j.cancel.store(true, Ordering::Relaxed);
                }
                Ok(s.sensor_job.as_ref().map(|j| j.json()).unwrap_or(Value::Null))
            }
        ),
        cmd!(
            query "photo.pixelDefects",
            "Hot Pixels of Photo",
            [],
            None,
            "{id?, limit?: 500} → {on, body, origin, fromMap: [[x, y, s]], fromMapCount, mapRefusal?: threeSamples | otherSize | otherPlace | unplacedFrame (why the body's map gives this photo nothing), found: [{x, y, s, kind, level}], candidates, noise, overflow}: what decoding the photo corrects: the body's confirmed pixels and the ones found in it (raw data coordinates); reads the file, changes nothing",
            has_active,
            pixel_defects
        ),
        cmd!(
            query "dust.pump",
            "Remove Dust Pump",
            [],
            None,
            "{} → {applied, job}: called every frame by the app: puts finished background Remove Dust results on their photos",
            always,
            pump
        ),
        cmd!(
            "spot.findDust",
            "Remove Dust",
            ["Photo", "Develop Settings"],
            None,
            "{sensitivity?: 0..100 (50), add?: bool (true), useMap?: bool (true: add the camera body's known dust, re-checked on this photo), replace?: bool (true: earlier auto-dust spots go), ids?: [photoId] (several: in the background, activity row \"Removing dust\"; default: the selection when more than one, else the active photo), wait?: bool} → one photo: {spots: [{x, y, size, mode, confirmed, confidence}], added, found, confirmed, fromMap, skippedOnDetail, unplaced, offPhoto, unmeasured, body, learnt, map: alone | noMapYet | used | stale | otherSensor | notSaved, mapNote?: what to do for stale / otherSensor / notSaved}; several: job (mapIssues lists the bodies whose map could not be used). Find sensor dust (small soft dark spots on smooth areas) and heal each (or even it out: large faint ones); the spots are tagged auto dust; the photo also teaches its body's dust map",
            has_active,
            find_dust
        ),
    ]
}

/// The dust map builds: analyse and learn, oldest first.
fn dust_rebuild(s: &mut Session, p: &Value, rebuild: bool) -> Result<Value> {
    let c = if rebuild { "camera.dustMap.rebuild" } else { "camera.dustMap.learn" };
    let only = str_param(p, "body").map(str::to_string);
    let clear = rebuild && p.get("clear").and_then(Value::as_bool).unwrap_or(true);
    let ids: Vec<PhotoId> = photos(s, p)?.into_iter().filter(|id| s.catalog.photo(*id).is_some_and(|ph| ph.develops_raw())).collect();
    if ids.is_empty() {
        return Err(bad(c, "no raw photos to read (select some, or show the folder or collection that holds them)"));
    }
    // a rebuild clears each body's dust before its first photo is learnt: bodies whose photos are in the list
    if clear {
        let mut seen = HashSet::new();
        for id in &ids {
            if let Some(b) = photo_body(s, *id).filter(|b| only.as_ref().is_none_or(|o| o == b))
                && seen.insert(b.clone())
            {
                sensor_maps::clear(&b, false, true).map_err(|e| bad(c, e))?;
            }
        }
    }
    let (items, left_out) = dust_items(s, &ids);
    let sensitivity = f64_or(p, "sensitivity", 50.0) as f32;
    let job = Arc::new(SensorJob { what: "dust", total: items.len() + left_out.len(), ..Default::default() });
    job.left_out(left_out);
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    start(s, c, job, "Mapping sensor dust", wait, move |job, task| {
        // (one photo at a time, oldest first: a spot's time windows follow the order photos were taken in)
        for item in items {
            if job.cancel.load(Ordering::Relaxed) {
                break;
            }
            let id = item.id;
            let wanted = |b: &Option<String>| only.is_none() || *b == only;
            match crate::memory::in_background(|| analyse_item(item, sensitivity, false, true, only.as_deref())) {
                Ok((_, dust, body)) if wanted(&body) => {
                    job.note_map(&body, dust.map);
                    if let Some(b) = body {
                        job.bodies.lock().unwrap_or_else(PoisonError::into_inner).insert(b);
                    }
                }
                Ok(_) => {}
                Err(e) => job.fail(id, e),
            }
            job.step(task);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lanes of a build decode in parallel but the maps are written in the list's order: items that reach the turnstile
    /// in any order (the early ones slowest) go through it in order, and an item that ends without waiting (a read error, a
    /// panic) lets the later ones through instead of holding them forever.
    #[test]
    fn the_turnstile_lets_items_through_in_the_lists_order_however_they_arrive() {
        const N: usize = 6;
        let turnstile = Turnstile::new();
        let through = Mutex::new(Vec::new());
        std::thread::scope(|sc| {
            for index in (0..N).rev() {
                let (turnstile, through) = (&turnstile, &through);
                sc.spawn(move || {
                    // (item 0 is the slowest to read, the last the quickest)
                    std::thread::sleep(std::time::Duration::from_millis(25 * (N - index) as u64));
                    let ticket = turnstile.ticket(index);
                    if index == 2 {
                        return; // a read error: the ticket is dropped without waiting for a turn
                    }
                    ticket.wait_for_turn();
                    through.lock().unwrap_or_else(PoisonError::into_inner).push(index);
                });
            }
        });
        assert_eq!(*through.lock().unwrap_or_else(PoisonError::into_inner), vec![0, 1, 3, 4, 5]);
        // an item that panics lets the later ones through too
        let turnstile = Turnstile::new();
        std::thread::scope(|sc| {
            let t = &turnstile;
            let later = sc.spawn(move || {
                let ticket = t.ticket(1);
                ticket.wait_for_turn();
            });
            let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ticket = t.ticket(0);
                std::panic::panic_any("an item that panics")
            }));
            assert!(crashed.is_err());
            assert!(later.join().is_ok(), "item 1 was let through when item 0 panicked");
        });
    }

    /// Photos the maps refused are counted by reason in the job's output, which names them.
    #[test]
    fn a_jobs_json_counts_what_the_maps_did_with_each_photo() {
        let job = SensorJob::default();
        job.note_outcome(PixelOutcome::Counted { changed: false });
        job.note_outcome(PixelOutcome::AlreadyCounted);
        job.note_outcome(PixelOutcome::Refused(Refusal::OtherPlace));
        job.note_outcome(PixelOutcome::Refused(Refusal::OtherPlace));
        job.note_outcome(PixelOutcome::Refused(Refusal::ThreeSamples));
        let v = job.json();
        assert_eq!((v["counted"].clone(), v["alreadyCounted"].clone()), (json!(1), json!(1)));
        assert_eq!(v["refused"], json!({"otherPlace": 2, "threeSamples": 1}));
        let notes: Vec<&str> = v["refusedNotes"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(notes.iter().any(|n| n.starts_with("2 photo(s) not added") && n.contains("another crop mode")), "{v}");
    }
}
