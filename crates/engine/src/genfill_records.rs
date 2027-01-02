//! One record per paid request, in the photo's generative fill folder, from before it is sent until its result is on
//! the photo (`docs/generative-fill.md`, "Request records").
//!
//! `requests/<generation>.plan.json` and `<generation>.ref` hold what applying a reply needs;
//! `<generation>-<slot>.json` holds one request's state, with its reply (`.reply`) and pictures (`.<k>.img`) beside it.
//! Every file may have come with someone else's library: reads are size-capped, ids are validated, numbers are checked
//! before anything is sized by them, and file names are made from ids, never read from a record.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use lcc_catalog::safe_file::write_atomic;
use lcc_develop::{GenFill, GenStroke, Spot};
use lcc_genfill::cloud::{Billed, GenError, Image, Journal};
use lcc_genfill::patch::{MAX_PIXELS, MAX_SIDE};
use lcc_raster::Rgb32f;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::genfill::{self, PatchCache, Plan, Record};
use crate::genfill_upload::Turn;

/// The folder in a photo's generative fill folder.
pub(crate) const DIR: &str = "requests";
const VERSION: u32 = 1;
const MAX_STATE: u64 = 64 << 10;
const MAX_PLAN: u64 = 16 << 20;
/// Most of all a photo's plans read at once (a folder may be anyone's).
const MAX_PLANS: u64 = 64 << 20;
const MAX_REPLY: usize = 96 << 20;
const MAX_PICTURE: u64 = 64 << 20;
const MAX_SLOTS: u32 = 8;
const MAX_PICTURES: u32 = 8;
const MAX_GENERATIONS: usize = 256;
/// Most variations one generation keeps.
const MAX_VARIANTS: u32 = 64;
const DAMAGED: &str = "its record is damaged";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    /// Written before the request is posted. Still so later: the app stopped with no answer.
    Sending,
    /// The service took it and says where its result will be.
    Accepted,
    /// Every picture it made is on disk.
    Received,
    /// Over without a result.
    Failed,
    /// The service no longer has it.
    Gone,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Charged {
    No,
    Yes,
    #[default]
    Unknown,
}

impl From<Billed> for Charged {
    fn from(b: Billed) -> Charged {
        match b {
            Billed::No => Charged::No,
            Billed::Yes => Charged::Yes,
            Billed::Unknown => Charged::Unknown,
        }
    }
}

impl RequestState {
    /// How long ago it was sent, as far as this computer's clock tells.
    pub fn age(&self) -> std::time::Duration {
        std::time::Duration::from_secs(now().saturating_sub(self.time))
    }
}

/// One request (`<generation>-<slot>.json`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct RequestState {
    version: u32,
    pub state: State,
    #[serde(default)]
    pub billed: Charged,
    #[serde(default)]
    pub model: String,
    /// Seconds since 1970.
    #[serde(default)]
    pub time: u64,
    /// The pictures this request asked for.
    #[serde(default)]
    pub asked: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addresses: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
}

/// What a generation's requests were made for, and what applying a reply needs (`<generation>.plan.json`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Sent {
    pub version: u32,
    pub id: String,
    /// The file it was cut from.
    pub width: u32,
    pub height: u32,
    pub file_size: u64,
    pub provider: String,
    pub prompt: String,
    pub variations: u32,
    /// The key's last four characters (never the key).
    pub key_hint: String,
    pub mock: bool,
    /// The size asked for, before the person's Rotate.
    pub sent: (usize, usize),
    pub kind: Kind,
    /// `(slot, picture, variation)`: the variation each picture is written as, so that applying twice writes the same.
    #[serde(default)]
    pub reserved: Vec<(u32, u32, u32)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Kind {
    Area {
        stroke: u64,
        spot: Box<Spot>,
        plan: Box<Plan>,
        gain: f32,
        turn: Turn,
        /// Where on the file the stroke was ([`crate::Session::genfill_footing`]).
        #[serde(default)]
        on: Option<[f64; 5]>,
    },
    Edges {
        meta: Box<crate::expand::EdgeMeta>,
    },
}

/// A generation with requests still on record.
#[derive(Debug)]
pub(crate) struct Generation {
    pub id: String,
    /// `None`: damaged or missing (it can only be dismissed).
    pub sent: Option<Sent>,
    pub slots: BTreeMap<u32, RequestState>,
    /// `(slot, k)` of the pictures on disk.
    pub pictures: BTreeSet<(u32, u32)>,
    /// The requests whose reply is on disk.
    pub replies: BTreeSet<u32>,
}

impl Generation {
    /// The requests whose result the service can be asked for.
    pub fn fetchable(&self) -> impl Iterator<Item = (u32, &RequestState)> {
        self.sent
            .is_some()
            .then_some(())
            .into_iter()
            .flat_map(|()| self.slots.iter().filter(|(_, r)| r.state == State::Accepted && r.addresses.is_some()).map(|(s, r)| (*s, r)))
    }

    /// Whether request `slot`'s reply arrived whole and its pictures are still to be taken from it.
    fn unpacked(&self, slot: u32, r: &RequestState) -> bool {
        r.state == State::Sending && self.replies.contains(&slot) && self.sent.as_ref().is_some_and(|s| s.provider == "openai")
    }

    /// Whether anything of it is here to be applied: pictures, or a reply they are still to be taken from.
    pub fn ready(&self) -> bool {
        self.sent.is_some() && (!self.pictures.is_empty() || self.slots.iter().any(|(slot, r)| self.unpacked(*slot, r)))
    }

    /// Whether anything of it can still be had for nothing: a result at the service, or one here.
    pub fn recoverable(&self) -> bool {
        self.fetchable().next().is_some() || self.ready()
    }

    /// Whether a request of it got no result and may have been billed.
    pub fn maybe_billed(&self) -> bool {
        self.slots.iter().any(|(slot, r)| {
            let has_pictures = self.pictures.iter().any(|(s, _)| s == slot);
            !has_pictures && !self.unpacked(*slot, r) && r.billed != Charged::No && matches!(r.state, State::Sending | State::Failed | State::Gone)
        })
    }

    pub fn stroke(&self) -> Option<u64> {
        match &self.sent.as_ref()?.kind {
            Kind::Area { stroke, .. } => Some(*stroke),
            Kind::Edges { .. } => None,
        }
    }

    pub fn edges(&self) -> bool {
        matches!(self.sent.as_ref().map(|s| &s.kind), Some(Kind::Edges { .. }))
    }

    /// When its first request was made.
    pub fn time(&self) -> u64 {
        self.slots.values().map(|r| r.time).min().unwrap_or(0)
    }
}

fn now() -> u64 {
    web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn plan_path(photo_dir: &Path, id: &str) -> PathBuf {
    photo_dir.join(DIR).join(format!("{id}.plan.json"))
}
fn reference_path(photo_dir: &Path, id: &str) -> PathBuf {
    photo_dir.join(DIR).join(format!("{id}.ref"))
}
fn state_path(photo_dir: &Path, id: &str, slot: u32) -> PathBuf {
    photo_dir.join(DIR).join(format!("{id}-{slot}.json"))
}
fn reply_path(photo_dir: &Path, id: &str, slot: u32) -> PathBuf {
    photo_dir.join(DIR).join(format!("{id}-{slot}.reply"))
}
fn picture_path(photo_dir: &Path, id: &str, slot: u32, k: u32) -> PathBuf {
    photo_dir.join(DIR).join(format!("{id}-{slot}.{k}.img"))
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("could not create the generative fill folder: {e}"))?;
    }
    write_atomic(path, bytes).map_err(|e| format!("could not write a request record: {e}"))
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    write(path, &serde_json::to_vec(value).map_err(|e| e.to_string())?)
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path, max: u64) -> Option<T> {
    let bytes = lcc_readcap::read(path, max).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Write what generation `sent.id` is for, before any of its requests is posted.
pub(crate) fn start(photo_dir: &Path, sent: &Sent, reference: &[u8]) -> Result<(), String> {
    if !GenFill::valid_id(&sent.id) {
        return Err(DAMAGED.into());
    }
    let mut sent = sent.clone();
    // (applying needs the spot's shape and which fills it had, not where each of those was made)
    if let Kind::Area { spot, .. } = &mut sent.kind
        && let Some(g) = &mut spot.generated
    {
        g.made_for = None;
        g.earlier.iter_mut().for_each(|e| e.made_for = None);
    }
    // what could not be read back is not sent
    let plan = serde_json::to_vec(&sent).map_err(|e| e.to_string())?;
    if plan.len() as u64 > MAX_PLAN {
        return Err("this area is too detailed to keep a record of".into());
    }
    write(&reference_path(photo_dir, &sent.id), &miniz_oxide::deflate::compress_to_vec_zlib(reference, 1))?;
    write(&plan_path(photo_dir, &sent.id), &plan)
}

/// The reference data of generation `id`: exactly `len` bytes, or an error.
pub(crate) fn reference(photo_dir: &Path, id: &str, len: usize) -> Result<Vec<u8>, String> {
    // (zlib adds little to data that does not shrink)
    let max = (len as u64).saturating_add(len as u64 / 512).saturating_add(1024);
    let packed = lcc_readcap::read(&reference_path(photo_dir, id), max).map_err(|_| DAMAGED.to_string())?;
    let out = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&packed, len).map_err(|_| DAMAGED.to_string())?;
    if out.len() == len { Ok(out) } else { Err(DAMAGED.into()) }
}

/// What a file name in the records folder says: `(generation, slot and picture)`.
fn parse_name(name: &str) -> Option<(&str, Option<(u32, Part)>)> {
    let id = name.get(..16).filter(|id| GenFill::valid_id(id))?;
    let rest = name.get(16..)?;
    if rest == ".plan.json" {
        return Some((id, None));
    }
    let rest = rest.strip_prefix('-')?;
    let (slot, rest) = rest.split_once('.')?;
    let slot = slot.parse().ok().filter(|s| *s < MAX_SLOTS)?;
    let part = match rest {
        "json" => Part::State,
        "reply" => Part::Reply,
        _ => Part::Picture(rest.strip_suffix(".img")?.parse().ok().filter(|k| *k < MAX_PICTURES)?),
    };
    Some((id, Some((slot, part))))
}

enum Part {
    State,
    Reply,
    Picture(u32),
}

/// Every generation with a record in `photo_dir`, oldest first. Reads only.
pub(crate) fn read_all(photo_dir: &Path) -> Vec<Generation> {
    let Ok(entries) = std::fs::read_dir(photo_dir.join(DIR)) else { return Vec::new() };
    let mut found: BTreeMap<String, Generation> = BTreeMap::new();
    let mut plans = 0u64;
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        let Some((id, part)) = name.to_str().and_then(parse_name) else { continue };
        if found.len() >= MAX_GENERATIONS && !found.contains_key(id) {
            log::warn!("generative fill: more than {MAX_GENERATIONS} generations on record in {}: the rest are left", photo_dir.display());
            continue;
        }
        let g = found.entry(id.to_string()).or_insert_with(|| Generation {
            id: id.to_string(),
            sent: None,
            slots: BTreeMap::new(),
            pictures: BTreeSet::new(),
            replies: BTreeSet::new(),
        });
        match part {
            None => {
                plans = plans.saturating_add(entry.metadata().map_or(0, |m| m.len()));
                if plans <= MAX_PLANS {
                    g.sent = read_json::<Sent>(&plan_path(photo_dir, id), MAX_PLAN).filter(|s| s.version == VERSION && s.id == id);
                }
            }
            Some((slot, Part::State)) => {
                // (a state that cannot be read is a request whose outcome is not known)
                let state = read_json::<RequestState>(&state_path(photo_dir, id, slot), MAX_STATE).filter(|r| r.version == VERSION);
                g.slots.insert(
                    slot,
                    state.unwrap_or(RequestState {
                        version: VERSION,
                        state: State::Failed,
                        billed: Charged::Unknown,
                        model: String::new(),
                        time: 0,
                        asked: 0,
                        addresses: None,
                        failure: Some(DAMAGED.into()),
                    }),
                );
            }
            Some((slot, Part::Reply)) => {
                g.replies.insert(slot);
            }
            Some((slot, Part::Picture(k))) => {
                g.pictures.insert((slot, k));
            }
        }
    }
    // (a plan written for requests that never were is nothing to show)
    let mut out: Vec<Generation> = found.into_values().filter(|g| !g.slots.is_empty()).collect();
    out.sort_by(|a, b| a.time().cmp(&b.time()).then_with(|| a.id.cmp(&b.id)));
    out
}

pub(crate) fn read(photo_dir: &Path, id: &str) -> Option<Generation> {
    read_all(photo_dir).into_iter().find(|g| g.id == id)
}

fn remove_file(path: &Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("generative fill: could not remove {}: {e}", path.display());
    }
}

fn remove_slot(photo_dir: &Path, id: &str, slot: u32) {
    for k in 0..MAX_PICTURES {
        remove_file(&picture_path(photo_dir, id, slot, k));
    }
    remove_file(&reply_path(photo_dir, id, slot));
    // last: while it is there the request is on record
    remove_file(&state_path(photo_dir, id, slot));
}

/// Remove generation `id`'s plan when no request of it is on record (any more, or ever).
pub(crate) fn tidy(photo_dir: &Path, id: &str) {
    if (0..MAX_SLOTS).any(|slot| state_path(photo_dir, id, slot).exists()) {
        return;
    }
    remove_file(&reference_path(photo_dir, id));
    remove_file(&plan_path(photo_dir, id));
}

/// Throw away everything on record of generation `id`.
pub(crate) fn remove(photo_dir: &Path, id: &str) {
    if !GenFill::valid_id(id) {
        return;
    }
    for slot in 0..MAX_SLOTS {
        remove_slot(photo_dir, id, slot);
    }
    tidy(photo_dir, id);
}

/// Throw away the requests of generation `id` that hold no result and nothing to fetch one by: the person has approved
/// sending again.
pub(crate) fn supersede(photo_dir: &Path, g: &Generation) {
    for (slot, r) in &g.slots {
        let has_pictures = g.pictures.iter().any(|(s, _)| s == slot);
        if !has_pictures && !g.unpacked(*slot, r) && matches!(r.state, State::Sending | State::Failed | State::Gone) {
            remove_slot(photo_dir, &g.id, *slot);
        }
    }
    tidy(photo_dir, &g.id);
}

/// The person approved sending this area (`stroke`; `None`: the edges) again and generation `new` has gone: throw away
/// what earlier requests for it left with nothing to fetch.
pub(crate) fn supersede_earlier(photo_dir: &Path, new: &str, stroke: Option<u64>) {
    let same = |g: &Generation| stroke.map_or_else(|| g.edges(), |k| g.stroke() == Some(k));
    for g in read_all(photo_dir).iter().filter(|g| g.id != new && g.maybe_billed() && same(g)) {
        supersede(photo_dir, g);
    }
}

/// Generation `id`'s pictures were applied as they arrived, not all of them having been saved: its answered requests
/// leave the record.
pub(crate) fn applied_from_memory(photo_dir: &Path, id: &str) {
    let Some(g) = read(photo_dir, id) else { return };
    for (&slot, r) in &g.slots {
        if matches!(r.state, State::Sending | State::Received) {
            remove_slot(photo_dir, id, slot);
        }
    }
    tidy(photo_dir, id);
}

/// Writes one generation's requests down as they happen.
pub(crate) struct Writer {
    photo_dir: PathBuf,
    id: String,
    /// Pictures asked for by each request.
    asked: u32,
    /// The first write that failed after a request had left.
    broken: Mutex<Option<String>>,
    /// The requests a picture of which could not be saved.
    unsaved: Mutex<BTreeSet<u32>>,
}

impl Writer {
    pub fn new(photo_dir: &Path, id: &str, asked: u32) -> Writer {
        Writer { photo_dir: photo_dir.to_path_buf(), id: id.to_string(), asked, broken: Mutex::default(), unsaved: Mutex::default() }
    }

    /// Why something that arrived could not be saved.
    pub fn broken(&self) -> Option<String> {
        self.broken.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn note(&self, r: Result<(), String>) {
        if let Err(e) = r {
            log::warn!("generative fill: {e}");
            self.broken.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert(e);
        }
    }

    fn update(&self, slot: u32, change: impl FnOnce(&mut RequestState)) {
        let path = state_path(&self.photo_dir, &self.id, slot);
        let Some(mut r) = read_json::<RequestState>(&path, MAX_STATE) else {
            return self.note(Err("a request record is gone or damaged".into()));
        };
        change(&mut r);
        self.note(write_json(&path, &r));
    }
}

impl Journal for Writer {
    fn sending(&self, slot: u32, model: &str) -> Result<(), String> {
        if slot >= MAX_SLOTS {
            return Err("too many requests for one area".into());
        }
        let r = RequestState {
            version: VERSION,
            state: State::Sending,
            billed: Charged::Unknown,
            model: model.to_string(),
            time: now(),
            asked: self.asked,
            addresses: None,
            failure: None,
        };
        write_json(&state_path(&self.photo_dir, &self.id, slot), &r)
    }

    fn accepted(&self, slot: u32, addresses: &Value) {
        self.update(slot, |r| {
            r.state = State::Accepted;
            r.addresses = Some(addresses.clone());
        });
    }

    fn replied(&self, slot: u32, reply: &[u8]) {
        if slot < MAX_SLOTS && reply.len() <= MAX_REPLY {
            self.note(write(&reply_path(&self.photo_dir, &self.id, slot), reply));
        }
    }

    fn picture(&self, slot: u32, k: u32, bytes: &[u8]) {
        let saved = if slot >= MAX_SLOTS || k >= MAX_PICTURES || bytes.len() as u64 > MAX_PICTURE {
            Err("the reply holds more than is kept".into())
        } else {
            write(&picture_path(&self.photo_dir, &self.id, slot, k), bytes)
        };
        if saved.is_err() {
            self.unsaved.lock().unwrap_or_else(PoisonError::into_inner).insert(slot);
        }
        self.note(saved);
    }

    fn received(&self, slot: u32) {
        // (not all of it is here: the request stays as it was, to be fetched or taken from its reply again)
        if self.unsaved.lock().unwrap_or_else(PoisonError::into_inner).contains(&slot) {
            return;
        }
        self.update(slot, |r| {
            r.state = State::Received;
            r.billed = Charged::Yes;
        });
    }

    fn failed(&self, slot: u32, error: &GenError, billed: Billed) {
        // (what certainly cost nothing is no record to keep: there is nothing to fetch and nothing to warn of)
        if billed == Billed::No {
            // (the plan stays: the same generation may be posted again at once, to another model)
            return remove_slot(&self.photo_dir, &self.id, slot);
        }
        self.update(slot, |r| {
            r.state = State::Failed;
            r.billed = billed.into();
            r.failure = Some(error.to_string());
        });
    }

    fn gone(&self, slot: u32) {
        self.update(slot, |r| r.state = State::Gone);
    }
}

/// A plan read from disk is sized as a plan made here is.
fn check_plan(p: &Plan) -> Result<(), String> {
    let small = |v: usize| v <= 1 << 17;
    let [x0, y0, x1, y1] = p.rect;
    let [cx0, cy0, cx1, cy1] = p.tile.crop;
    let inside = |a: usize, b: usize, side: usize| a < b && b <= side;
    let area = |w: usize, h: usize| (w as u64).saturating_mul(h as u64) <= MAX_PIXELS;
    let ok = small(p.src_w)
        && small(p.src_h)
        && inside(x0, x1, p.src_w)
        && inside(y0, y1, p.src_h)
        && inside(cx0, cx1, p.src_w)
        && inside(cy0, cy1, p.src_h)
        && area(x1 - x0, y1 - y0)
        && p.tile.pad.iter().all(|v| small(*v))
        && small(p.tile.send.0)
        && small(p.tile.send.1)
        && area(p.tile.canvas().0, p.tile.canvas().1)
        && area(p.tile.send.0, p.tile.send.1)
        && p.tile.canvas().0.max(p.tile.canvas().1) <= MAX_SIDE as usize * 2
        && p.dabs.len() <= 20_000
        && p.dabs.iter().all(|(x, y, r)| x.is_finite() && y.is_finite() && r.is_finite() && *r >= 0.0)
        && p.feather.is_finite()
        && p.feather >= 0.0
        && p.ring.is_finite()
        && p.ring >= 0.0
        && p.opacity.is_finite()
        && p.scale.is_finite()
        && p.scale > 0.0;
    if ok { Ok(()) } else { Err(DAMAGED.into()) }
}

/// The reference data of an area: the area of what was uploaded (RGB, `f32` LE) and where its patch weighs nothing.
pub(crate) fn area_reference(base: &Rgb32f, keep_out: &[bool]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    out.try_reserve_exact(base.data.len().saturating_mul(13)).map_err(|_| "not enough memory to keep the area".to_string())?;
    out.extend(base.data.iter().flatten().flat_map(|v| v.to_le_bytes()));
    out.extend((0..base.data.len()).map(|i| u8::from(keep_out.get(i) == Some(&true))));
    Ok(out)
}

fn read_area_reference(photo_dir: &Path, id: &str, (w, h): (usize, usize)) -> Result<(Rgb32f, Vec<bool>), String> {
    let n = w.checked_mul(h).filter(|n| *n as u64 <= MAX_PIXELS).ok_or(DAMAGED)?;
    let bytes = reference(photo_dir, id, n.checked_mul(13).ok_or(DAMAGED)?)?;
    let (pixels, keep) = bytes.split_at_checked(n * 12).ok_or(DAMAGED)?;
    let data = pixels
        .as_chunks::<12>()
        .0
        .iter()
        .map(|p| [0, 4, 8].map(|i| p.get(i..i + 4).and_then(|b| b.try_into().ok()).map_or(0.0, f32::from_le_bytes)))
        .collect();
    Ok((Rgb32f { width: w, height: h, data }, keep.iter().map(|v| *v != 0).collect()))
}

/// Write the pictures of the requests whose reply is here and whose pictures are not all saved.
fn unpack_replies(photo_dir: &Path, g: &Generation) {
    for (&slot, r) in g.slots.iter().filter(|(slot, r)| g.unpacked(**slot, r)) {
        let Ok(reply) = lcc_readcap::read(&reply_path(photo_dir, &g.id, slot), MAX_REPLY as u64) else { continue };
        let pictures = lcc_genfill::cloud::openai_pictures(&reply);
        let writer = Writer::new(photo_dir, &g.id, r.asked);
        let mut any = false;
        for (k, bytes) in pictures.iter().take(r.asked.clamp(1, MAX_PICTURES) as usize).enumerate() {
            if let Some(bytes) = bytes {
                writer.picture(slot, k as u32, bytes);
                any = true;
            }
        }
        if any {
            writer.received(slot);
        } else {
            // there is nothing to be had from it, ever
            writer.update(slot, |r| {
                r.state = State::Failed;
                r.failure = Some("the reply held no picture".into());
            });
        }
    }
}

const UNSAVED: &str =
    "its pictures could not all be saved or read: what arrived is kept. Check the free disk space, then apply it from Requests on record";

/// The pictures of a generation on disk.
struct Pictures {
    /// Decoded, in the order of their requests: `(slot, k, picture)`.
    found: Vec<(u32, u32, Image)>,
    /// Read, and not a picture.
    bad: Vec<(u32, u32)>,
    /// Not read this time (the disk, a share): they are left as they are.
    unread: Vec<(u32, u32)>,
}

fn pictures(photo_dir: &Path, g: &Generation) -> Pictures {
    let mut all = Pictures { found: Vec::new(), bad: Vec::new(), unread: Vec::new() };
    for &(slot, k) in &g.pictures {
        let Ok(bytes) = lcc_readcap::read(&picture_path(photo_dir, &g.id, slot, k), MAX_PICTURE) else {
            all.unread.push((slot, k));
            continue;
        };
        match lcc_genfill::cloud::util::picture_decode_rgb(&bytes) {
            Ok((width, height, rgb)) => all.found.push((slot, k, Image { width, height, rgb })),
            Err(_) => all.bad.push((slot, k)),
        }
    }
    all
}

const UNREAD: &str = "a picture it sent could not be read from the disk: try again";

/// The size a picture has when it is the size asked for (`sent`, turned as it was).
pub(crate) fn turned((w, h): (usize, usize), turn: Turn) -> (usize, usize) {
    if turn.swaps_axes() { (h, w) } else { (w, h) }
}

/// One area's patch from one picture.
#[allow(clippy::too_many_arguments)]
pub(crate) fn area_layer(
    base: &Rgb32f,
    plan: &Plan,
    keep_out: &[bool],
    turn: Turn,
    neutral: lcc_genfill::Neutral,
    img: &Image,
    provider: &str,
) -> Result<lcc_genfill::PatchLayer, String> {
    let field = plan.field();
    let res = genfill::receive(img, neutral, &plan.tile, turn).ok_or("the provider sent an unreadable image")?;
    let mut g = genfill::variation_canvas(base)?;
    genfill::paste(plan, &field, &plan.tile, &res, &mut g);
    genfill::finish(base, plan, &field, g, provider, neutral, keep_out)
}

/// The generation's fill as a spot keeps it, with `variants` variations.
pub(crate) fn area_fill(id: &str, variants: u32, provider: &str, prompt: &str, spot: &Spot, stroke: u64, scale: f64) -> GenFill {
    GenFill {
        id: id.to_string(),
        variants,
        variant: 0,
        provider: provider.to_string(),
        prompt: prompt.trim().to_string(),
        stroke,
        scale,
        made_for: Some(GenStroke { points: spot.points.clone(), size: spot.size }),
        earlier: Vec::new(),
        place: 0,
    }
}

/// What applying an area's pictures made.
pub(crate) struct Applied {
    pub fill: GenFill,
    pub spot: Spot,
    /// The variations asked for.
    pub asked: u32,
    pub warnings: Vec<String>,
}

/// Write the patches of the pictures generation `id` has on disk, as variations of its fill. `None` when it has none.
/// A picture of another size than was asked for is an error that keeps it, unless `resize`. Requests whose pictures are
/// all written leave the record.
pub(crate) fn apply_area(photo_dir: &Path, id: &str, resize: bool, cache: &PatchCache) -> Result<Option<Applied>, String> {
    let Some(g) = read(photo_dir, id) else { return Ok(None) };
    unpack_replies(photo_dir, &g);
    let Some(g) = read(photo_dir, id) else { return Ok(None) };
    if g.pictures.is_empty() {
        return if g.ready() { Err(UNSAVED.into()) } else { Ok(None) };
    }
    let mut sent = g.sent.clone().ok_or(DAMAGED)?;
    let Kind::Area { stroke, spot, plan, gain, turn, .. } = sent.kind.clone() else { return Err("that fill is not of an area".into()) };
    check_plan(&plan)?;
    if plan.tile.send != sent.sent || !gain.is_finite() || gain <= 0.0 {
        return Err(DAMAGED.into());
    }
    let Pictures { found, bad, unread } = pictures(photo_dir, &g);
    let unreadable = |g: &Generation| {
        for &(slot, k) in &bad {
            // (what is still at the service is fetched again; the rest stays, set aside, and on record as paid)
            let path = picture_path(photo_dir, &g.id, slot, k);
            if g.slots.get(&slot).is_some_and(|r| r.state == State::Accepted) {
                remove_file(&path);
                continue;
            }
            if let Err(e) = std::fs::rename(&path, path.with_extension("bad")) {
                log::warn!("generative fill: could not set aside {}: {e}", path.display());
            }
            if !found.iter().any(|(s, ..)| *s == slot) {
                Writer::new(photo_dir, &g.id, 0).update(slot, |r| {
                    r.state = State::Failed;
                    r.billed = Charged::Yes;
                    r.failure = Some("the picture it sent cannot be read".into());
                });
            }
        }
    };
    if found.is_empty() {
        unreadable(&g);
        return Err(if unread.is_empty() { "the provider sent an unreadable image" } else { UNREAD }.into());
    }
    let asked = turned(sent.sent, turn);
    if let Some((_, _, img)) = found.iter().find(|(_, _, i)| (i.width, i.height) != asked)
        && !resize
    {
        return Err(format!(
            "the service returned a {}×{} picture for a {}×{} request: it is kept, and Apply resized uses it anyway",
            img.width, img.height, asked.0, asked.1
        ));
    }
    let [x0, y0, x1, y1] = plan.rect;
    let (base, keep_out) = read_area_reference(photo_dir, id, (x1 - x0, y1 - y0))?;
    let record_path = photo_dir.join(genfill::record_name(id));
    let before = genfill::read_record(&record_path).map_or(0, |r| r.fill.variants).min(MAX_VARIANTS);
    let mut next = sent.reserved.iter().map(|r| r.2.saturating_add(1)).max().unwrap_or(0).max(before);
    let mut numbered = Vec::new();
    for (slot, k, img) in &found {
        let variant = match sent.reserved.iter().find(|r| r.0 == *slot && r.1 == *k) {
            Some(r) => r.2,
            None => {
                sent.reserved.push((*slot, *k, next));
                next = next.saturating_add(1);
                next - 1
            }
        };
        if variant >= MAX_VARIANTS {
            return Err("this fill has too many variations".into());
        }
        numbered.push((variant, img));
    }
    write_json(&plan_path(photo_dir, id), &sent)?;
    let variants = numbered.iter().map(|(v, _)| v + 1).max().unwrap_or(0).max(before);
    let fill = area_fill(id, variants, &sent.provider, &sent.prompt, &spot, stroke, plan.scale);
    // one variation at a time, its copy of the area reserved fallibly: the memory a fill takes is one area's worth
    for (variant, img) in numbered {
        let layer = area_layer(&base, &plan, &keep_out, turn, lcc_genfill::Neutral { gain }, img, &sent.provider)?;
        let path = photo_dir.join(fill.file_name(variant));
        genfill::write_patch(&path, &layer)?;
        cache.forget(&path);
    }
    // the record that lets it be restored whatever happens to its spot (written before it is shown)
    genfill::write_record(&record_path, &Record { fill: fill.clone(), made: now() })?;
    unreadable(&g);
    for (&slot, r) in &g.slots {
        if !found.iter().any(|(s, ..)| *s == slot) {
            continue;
        }
        if r.state == State::Accepted || g.unpacked(slot, r) || unread.iter().any(|(s, _)| *s == slot) {
            // some of its pictures are still at the service, in its reply or unread here: only those written go
            for (_, k, _) in found.iter().filter(|(s, ..)| *s == slot) {
                remove_file(&picture_path(photo_dir, id, slot, *k));
            }
        } else {
            remove_slot(photo_dir, id, slot);
        }
    }
    tidy(photo_dir, id);
    let mut warnings = Vec::new();
    if !bad.is_empty() {
        warnings.push("one of the pictures the service sent cannot be read".to_string());
    }
    if !unread.is_empty() {
        warnings.push(UNREAD.to_string());
    }
    if g.slots.iter().any(|(slot, r)| g.unpacked(*slot, r)) {
        warnings.push(UNSAVED.to_string());
    }
    if plan.scale < 0.95 {
        warnings.push(format!(
            "generated at {:.0} % of the photo's resolution: the filled area is softer than the rest (paint a smaller area for a sharper fill)",
            plan.scale * 100.0
        ));
    }
    if sent.mock {
        warnings.push("made by the local mock server (<PREFIX>_GENFILL_MOCK), not a provider".into());
    }
    Ok(Some(Applied { fill, spot: *spot, asked: sent.variations, warnings }))
}

/// The first picture Fill Edges generation `id` has on disk, with what applying it needs. [`remove`] takes it off the
/// record once the fill is kept.
pub(crate) fn edge_picture(photo_dir: &Path, id: &str, resize: bool) -> Result<Option<(Box<crate::expand::EdgeMeta>, Sent, Image)>, String> {
    let Some(g) = read(photo_dir, id) else { return Ok(None) };
    unpack_replies(photo_dir, &g);
    let Some(g) = read(photo_dir, id) else { return Ok(None) };
    if g.pictures.is_empty() {
        return if g.ready() { Err(UNSAVED.into()) } else { Ok(None) };
    }
    let sent = g.sent.clone().ok_or(DAMAGED)?;
    let Kind::Edges { meta } = sent.kind.clone() else { return Err("that fill is not of the edges".into()) };
    let Pictures { found, unread, .. } = pictures(photo_dir, &g);
    let Some((_, _, img)) = found.into_iter().next() else {
        return Err(if unread.is_empty() { "the provider sent an unreadable image" } else { UNREAD }.into());
    };
    // (the size on record for the edges is the picture's own, already turned)
    let asked = sent.sent;
    if (img.width, img.height) != asked && !resize {
        return Err(format!(
            "the service returned a {}×{} picture for a {}×{} request: it is kept, and Apply resized uses it anyway",
            img.width, img.height, asked.0, asked.1
        ));
    }
    Ok(Some((meta, sent, img)))
}
