//! `faces.buildThumbnails`: render the People view's face tiles ahead of the scrolling that asks
//! for them (issue #1691).
//!
//! A face tile ([`crate::Session::face_job`]) is cut from the photo's preview (or, for an unedited
//! raw, from the camera's embedded JPEG) and kept in the thumbnail cache, memory and the library's
//! disk cache, under the key the People view asks for. The view builds a tile the first time it
//! scrolls past it, which on a big library means a render every few tiles; this builds them all at
//! once — every named and unnamed face of the library (the ignored ones are left out of People, so
//! their tiles are never asked for) at one tile edge — so scrolling is a texture upload from the
//! cache afterwards, also in a later session. `wait: true` runs it there and then (the CLI, tests);
//! otherwise it runs in the background, a cancellable row in the activity stack.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use lcc_catalog::PhotoId;
use serde_json::{Value, json};

use crate::{Result, Session};

const C: &str = "faces.buildThumbnails";
/// The activity row's label (translated by the frontend).
pub const LABEL: &str = "Building face thumbnails";
/// The tile edge built when the caller does not name one (`face_edge` keeps it on the 16 px step
/// the People view's tiles ask for). A frontend passes what its tiles are now, so the run fills the
/// cache keys it will ask for.
const DEFAULT_EDGE: usize = 256;
/// The most lanes a run takes.
const MAX_LANES: usize = 8;
/// How many lanes a background run keeps: face tiles are small, but a lane may decode an edited
/// raw's source, and two leave the photo on screen and the face scan their room.
const BACKGROUND_LANES: usize = 2;

/// A run in the background, and what it has done so far. The counters are shared with its lanes.
pub struct FaceThumbs {
    cancel: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    /// The face tiles the run is for, and the edge they are built at (the cache key's step).
    total: u64,
    edge: usize,
    built: Arc<AtomicU64>,
    failed: Arc<AtomicU64>,
}

impl FaceThumbs {
    fn json(&self) -> Value {
        let finished = self.finished.load(Ordering::Relaxed);
        let built = self.built.load(Ordering::Relaxed);
        json!({
            "active": !finished,
            "done": finished,
            "total": self.total,
            "built": built.min(self.total),
            "failed": self.failed.load(Ordering::Relaxed),
            "cancelled": self.cancel.load(Ordering::Relaxed),
            "edge": self.edge,
        })
    }
}

/// Lanes of a run that waits (a CLI or test run): an eighth of the computer's threads, 1–4 (each
/// lane may hold one decoded source at a time, as the preview build's lanes do).
fn default_lanes() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get() / 8).clamp(1, 4)
}

/// `jobs` dealt out to `lanes` lanes in turn, so the first faces are built first.
fn split(jobs: Vec<crate::media::RenderJob>, lanes: usize) -> Vec<Vec<crate::media::RenderJob>> {
    let lanes = lanes.max(1);
    let mut out: Vec<Vec<crate::media::RenderJob>> = (0..lanes).map(|_| Vec::new()).collect();
    for (i, j) in jobs.into_iter().enumerate() {
        if let Some(lane) = out.get_mut(i % lanes) {
            lane.push(j);
        }
    }
    out.retain(|l| !l.is_empty());
    out
}

/// What the lanes count, shared.
#[derive(Clone)]
struct Counter {
    built: Arc<AtomicU64>,
    failed: Arc<AtomicU64>,
    seen: Arc<AtomicU64>,
    total: u64,
}

impl Counter {
    fn add(&self, r: &crate::media::RenderResult) {
        match r.rendered {
            Ok(_) => {
                self.built.fetch_add(1, Ordering::Relaxed);
            }
            Err(_) => {
                self.failed.fetch_add(1, Ordering::Relaxed);
            }
        }
        let n = self.seen.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        if n.is_multiple_of(500) {
            log::info!("faces.buildThumbnails: {n} of {} face tiles", self.total);
        }
    }
}

/// One lane's tiles built: each job's picture, rendered or found in the cache, goes to the thumbnail
/// cache the job carries; a face the People view has shown already costs a lookup. `each` reports
/// every tile to the caller (the activity row's progress); a cancelled lane stops before its next
/// tile, the one being built always finishes.
fn build_lane(lane: Vec<crate::media::RenderJob>, cancel: &AtomicBool, count: &Counter, mut each: impl FnMut(&crate::media::RenderResult)) {
    for job in lane {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let r = job.run();
        count.add(&r);
        each(&r);
    }
}

/// `faces.buildThumbnails`.
pub fn build(s: &mut Session, p: &Value) -> Result<Value> {
    let running = s.face_thumbs.as_ref().filter(|r| !r.finished.load(Ordering::Relaxed));
    if p.get("status").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(s.face_thumbs.as_ref().map_or_else(|| json!({"active": false, "done": false}), |r| r.json()));
    }
    if p.get("cancel").and_then(Value::as_bool).unwrap_or(false) {
        if let Some(r) = running {
            r.cancel.store(true, Ordering::Relaxed);
        }
        return Ok(json!({"cancelled": running.is_some()}));
    }
    if running.is_some() {
        return Err(crate::cmd::bad(C, "a run is in progress already (`{\"cancel\": true}` stops it)"));
    }
    let edge = crate::media::face_edge(p.get("edge").and_then(Value::as_u64).map_or(DEFAULT_EDGE, |n| usize::try_from(n).unwrap_or(DEFAULT_EDGE)));
    // every face the People view shows, with the box its tile is shown by (the detector's, once the
    // scan has looked at the photo, else the region's own): the same keys the view asks for
    let mut faces: Vec<(PhotoId, lcc_geom::Rect)> = Vec::new();
    for ph in s.catalog.photos().filter(|ph| ph.in_library()) {
        for r in ph.meta.regions.iter().filter(|r| r.kind == lcc_meta::RegionKind::Face) {
            faces.push((ph.id, s.face_view(ph.id, r.rect)));
        }
    }
    let mut jobs: Vec<crate::media::RenderJob> = Vec::with_capacity(faces.len());
    for (id, rect) in &faces {
        if let Some(job) = s.face_job(*id, *rect, edge) {
            jobs.push(job);
        }
    }
    let run = FaceThumbs {
        cancel: Arc::default(),
        finished: Arc::default(),
        total: jobs.len() as u64,
        edge,
        built: Arc::default(),
        failed: Arc::default(),
    };
    let count = Counter { built: run.built.clone(), failed: run.failed.clone(), seen: Arc::default(), total: run.total };
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false) || cfg!(target_arch = "wasm32");
    let lanes = p
        .get("lanes")
        .and_then(Value::as_u64)
        .map(|n| n.clamp(1, MAX_LANES as u64) as usize)
        .unwrap_or(if wait { default_lanes() } else { BACKGROUND_LANES })
        .min(jobs.len().max(1));
    let n_lanes = lanes;
    let lanes = split(jobs, lanes);
    if wait {
        let t0 = web_time::Instant::now();
        std::thread::scope(|sc| {
            let mut inline = Vec::new();
            let mut handles = Vec::new();
            for lane in lanes {
                let (cancel, count) = (&run.cancel, count.clone());
                let job = {
                    let lane = lane.clone();
                    move || build_lane(lane, cancel, &count, |_| ())
                };
                match std::thread::Builder::new().name("face-thumbs".into()).spawn_scoped(sc, job) {
                    Ok(h) => handles.push(h),
                    Err(_) => inline.push(lane),
                }
            }
            for lane in inline {
                build_lane(lane, &run.cancel, &count, |_| ());
            }
            for h in handles {
                if h.join().is_err() {
                    log::error!("faces.buildThumbnails: a lane stopped unexpectedly");
                }
            }
        });
        run.finished.store(true, Ordering::Relaxed);
        let mut out = run.json();
        out["ms"] = json!(t0.elapsed().as_millis() as u64);
        out["lanes"] = json!(n_lanes);
        return Ok(out);
    }
    let task = s.activity.start_batch("faceThumbs", LABEL, crate::activity::Cancel::Flag(run.cancel.clone()));
    task.progress(0, run.total);
    let (flag, finished) = (run.cancel.clone(), run.finished.clone());
    std::thread::Builder::new()
        .name("face-thumbs".into())
        .spawn(move || {
            let mut handles = Vec::new();
            let mut inline = Vec::new();
            for lane in lanes {
                let (flag, count, row) = (flag.clone(), count.clone(), task.handle());
                let job = {
                    let lane = lane.clone();
                    move || {
                        build_lane(lane, &flag, &count, |r| {
                            if r.rendered.is_ok() {
                                row.item_done();
                            } else if let Err(e) = &r.rendered {
                                row.item_failed(e);
                            }
                        })
                    }
                };
                match std::thread::Builder::new().name("face-thumbs".into()).spawn(job) {
                    Ok(h) => handles.push(h),
                    Err(_) => inline.push(lane),
                }
            }
            for lane in inline {
                build_lane(lane, &flag, &count, |r| {
                    if r.rendered.is_ok() {
                        task.item_done();
                    } else if let Err(e) = &r.rendered {
                        task.item_failed(e);
                    }
                });
            }
            for h in handles {
                if h.join().is_err() {
                    log::error!("faces.buildThumbnails: a lane stopped unexpectedly");
                }
            }
            finished.store(true, Ordering::Relaxed);
            drop(task);
        })
        .map_err(|e| crate::cmd::bad(C, format!("could not start ({e})")))?;
    let out = run.json();
    s.face_thumbs = Some(Arc::new(run));
    Ok(out)
}
