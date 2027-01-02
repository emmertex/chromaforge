//! Local stand-in for the providers, for tests and account-free trials (`lcc-cli genfill-mock`);
//! `127.0.0.1` only. Speaks each provider's request/response shapes (as the providers document
//! them; a request with a field, a model or a path those pages don't have, or without one they
//! require, is refused, though the real services may overlook an extra field):
//!
//! | Provider | Requests |
//! |---|---|
//! | OpenAI | `POST /v1/images/edits` (multipart) → `{data: [{b64_json}]}` |
//! | BFL | `POST /v1/flux-tools/erase-v1` (JSON; `/v1/flux-2-pro` takes no mask: the selection is the solid green in `input_image`) → `{id, polling_url}`; `GET /v1/get_result?id=` → `{status: "Ready", result: {sample}}`; `GET /mock/sample/<id>.png` |
//! | fal | `POST /fal-ai/flux-pro/v1/fill`, `/fal-ai/object-removal/mask` (JSON, data URIs) → `{request_id, status_url, response_url}`; `GET …/requests/<id>/status`, `GET …/requests/<id>` → `{images: [{url}]}` |
//!
//! Each request must carry the provider's auth header with the expected key (when set), else the
//! provider's 401. What fills the hole is the caller's [`Filler`]; the CLI uses the app's own
//! content-aware fill, so the raw-level round trip is checkable with real photos, offline.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};

use super::util::{b64_decode, b64_encode, data_uri_bytes, parse_multipart, png_decode_mask, png_decode_rgb, png_encode};

/// Fills a hole: `(w, h, rgb, mask (255 = fill), variation) → rgb` (all interleaved 8-bit).
pub type Filler = Arc<dyn Fn(usize, usize, &[u8], &[u8], u32) -> Vec<u8> + Send + Sync>;

/// The fields a documented request takes, and those it must have.
struct Shape {
    takes: &'static [&'static str],
    needs: &'static [&'static str],
}

const OPENAI_EDIT: Shape = Shape {
    takes: &[
        "background",
        "image",
        "image[]",
        "input_fidelity",
        "mask",
        "model",
        "moderation",
        "n",
        "output_compression",
        "output_format",
        "partial_images",
        "prompt",
        "quality",
        "response_format",
        "size",
        "stream",
        "user",
    ],
    needs: &["model", "prompt"],
};
const OPENAI_EDIT_MODELS: [&str; 3] = ["gpt-image-2.6-sunburst", "gpt-image-2.5-sunburst", "gpt-image-2"];
/// Whether the mock has OpenAI model `model`: a documented one, or `own`, the model its own environment names for the
/// app to try (`<PREFIX>_GENFILL_OPENAI_MODEL`).
pub(super) fn openai_has(model: &str, own: Option<&str>) -> bool {
    OPENAI_EDIT_MODELS.contains(&model) || own == Some(model)
}
const BFL_ERASE: Shape = Shape {
    takes: &["dilate_pixels", "image", "mask", "output_format", "safety_tolerance", "seed", "user", "webhook_secret", "webhook_url"],
    needs: &["image", "mask"],
};
const BFL_FLUX2: Shape = Shape {
    takes: &[
        "disable_pup",
        "height",
        "input_image",
        "input_image_2",
        "input_image_3",
        "input_image_4",
        "input_image_5",
        "input_image_6",
        "input_image_7",
        "input_image_8",
        "output_format",
        "prompt",
        "safety_tolerance",
        "seed",
        "user",
        "webhook_secret",
        "webhook_url",
        "width",
    ],
    needs: &["prompt"],
};
const FAL_FILL: Shape = Shape {
    takes: &["enhance_prompt", "image_url", "mask_url", "num_images", "output_format", "prompt", "safety_tolerance", "seed", "sync_mode"],
    needs: &["image_url", "mask_url", "prompt"],
};
const FAL_REMOVE: Shape =
    Shape { takes: &["enable_safety_checker", "image_url", "mask_expansion", "mask_url", "model"], needs: &["image_url", "mask_url"] };
const FAL_REMOVE_MODELS: [&str; 4] = ["low_quality", "medium_quality", "high_quality", "best_quality"];

impl Shape {
    /// What is wrong with a request that has `fields`, if anything.
    fn fault(&self, fields: &[String]) -> Option<String> {
        if let Some(f) = fields.iter().find(|f| !self.takes.contains(&f.as_str())) {
            return Some(format!("unknown field `{f}`"));
        }
        self.needs.iter().find(|n| !fields.iter().any(|f| f == *n)).map(|n| format!("field `{n}` is required"))
    }
}

/// A request the mock saw (for tests): path, key match, form/JSON fields.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub authorized: bool,
    pub fields: Vec<String>,
    /// Received image size.
    pub image: Option<(usize, usize)>,
    pub store_io: Option<String>,
    /// How long it asked for what is hosted to be kept (`X-Fal-Object-Lifecycle-Preference`).
    pub lifecycle: Option<String>,
    /// Its `x-app-fal-disable-fallback` header.
    pub no_fallback: Option<String>,
    /// The prompt it received, where it was sent as text.
    pub prompt: Option<String>,
    /// The model field it received (OpenAI).
    pub model: Option<String>,
    /// [`pixel_sum`] of the picture and mask it received, where both were.
    pub sum: Option<u64>,
}

/// A checksum of a picture and its mask as received (for tests that compare them with what was shown).
pub fn pixel_sum(rgb: &[u8], mask: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (rgb, mask).hash(&mut h);
    h.finish()
}

struct State {
    key: Option<String>,
    filler: Filler,
    base: String,
    results: Mutex<HashMap<String, Vec<Vec<u8>>>>,
    seen: Mutex<Vec<Seen>>,
    next: AtomicU64,
    stop: AtomicBool,
    /// Paths whose next requests are read whole then dropped without a reply (connection breaks
    /// after the request arrived), with remaining counts.
    drops: Mutex<Vec<(String, usize)>>,
    /// OpenAI models answered with `400 The model '…' does not exist`.
    rejected: Mutex<Vec<String>>,
    /// Most images an OpenAI edit answers with (0: as many as asked).
    at_most: std::sync::atomic::AtomicU32,
    /// fal pictures marked in `has_nsfw_concepts`, by place.
    flagged: Mutex<Vec<usize>>,
    /// Pictures (OpenAI, fal) sent unreadable the next time, by place.
    spoiled: Mutex<Vec<usize>>,
    /// Statuses the next BFL jobs to be polled end with, and the jobs that did.
    ends: Mutex<(Vec<String>, HashMap<String, String>)>,
    /// fal jobs whose pictures are given as links.
    hosted: Mutex<std::collections::HashSet<String>>,
    /// A picture to store as the next fal result, whatever was asked.
    instead: Mutex<Option<Vec<u8>>>,
    /// Result statuses still to give out, and the ones given, by job.
    refusals: Mutex<(Vec<u16>, HashMap<String, u16>)>,
}

impl State {
    /// The status job `id`'s result is refused with, when it is ([`MockServer::refuse_result_next`]).
    fn refused(&self, id: &str) -> Option<u16> {
        let mut r = self.refusals.lock().unwrap_or_else(PoisonError::into_inner);
        if !r.1.contains_key(id) && !r.0.is_empty() {
            let status = r.0.remove(0);
            r.1.insert(id.to_string(), status);
        }
        r.1.get(id).copied()
    }

    /// How job `id` ended, when it was ended ([`MockServer::end_next`]).
    fn ended(&self, id: &str) -> Option<String> {
        let mut ends = self.ends.lock().unwrap_or_else(PoisonError::into_inner);
        if !ends.1.contains_key(id) && !ends.0.is_empty() {
            let status = ends.0.remove(0);
            ends.1.insert(id.to_string(), status);
        }
        ends.1.get(id).cloned()
    }
}

/// Running mock server; stops when dropped.
pub struct MockServer {
    state: Arc<State>,
    pub base: String,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Relaxed);
        // wake the accept loop
        let _ = TcpStream::connect(self.base.trim_start_matches("http://"));
    }
}

/// Simplest fill: every hole pixel = mean of the kept pixels, shifted a little per variation (so
/// variations differ).
pub fn mean_filler() -> Filler {
    Arc::new(|w, h, rgb, mask, var| {
        let (mut s, mut n) = ([0u64; 3], 0u64);
        for (i, m) in mask.iter().enumerate().take(w * h) {
            if *m < 128 {
                for c in 0..3 {
                    s[c] += u64::from(rgb.get(i * 3 + c).copied().unwrap_or(0));
                }
                n += 1;
            }
        }
        let mean = s.map(|v| (v / n.max(1)) as u8);
        let mut out = rgb.to_vec();
        for (i, m) in mask.iter().enumerate().take(w * h) {
            if *m >= 128 {
                for c in 0..3 {
                    if let Some(o) = out.get_mut(i * 3 + c) {
                        *o = mean[c].saturating_add((var % 3) as u8);
                    }
                }
            }
        }
        out
    })
}

impl MockServer {
    /// Serve on `127.0.0.1:port` (0 = any free port), requiring `key` (if given).
    pub fn start(port: u16, key: Option<&str>, filler: Filler) -> std::io::Result<MockServer> {
        let l = TcpListener::bind(("127.0.0.1", port))?;
        let base = format!("http://{}", l.local_addr()?);
        let state = Arc::new(State {
            key: key.map(str::to_string),
            filler,
            base: base.clone(),
            results: Mutex::new(HashMap::new()),
            seen: Mutex::new(Vec::new()),
            next: AtomicU64::new(1),
            stop: AtomicBool::new(false),
            drops: Mutex::new(Vec::new()),
            rejected: Mutex::new(Vec::new()),
            at_most: Default::default(),
            flagged: Mutex::new(Vec::new()),
            spoiled: Mutex::new(Vec::new()),
            ends: Default::default(),
            hosted: Default::default(),
            instead: Default::default(),
            refusals: Default::default(),
        });
        let st = state.clone();
        std::thread::Builder::new().name("genfill-mock".into()).spawn(move || {
            for s in l.incoming() {
                if st.stop.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(s) = s else { continue };
                let st = st.clone();
                let _ = std::thread::Builder::new().name("genfill-mock-conn".into()).spawn(move || {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(s, &st)));
                });
            }
        })?;
        Ok(MockServer { state, base })
    }

    /// Break the connection of the next `times` requests whose path starts with `prefix`, after
    /// reading them whole (counted as seen): a failure after the request reached the provider.
    pub fn drop_next(&self, prefix: &str, times: usize) {
        self.state.drops.lock().unwrap_or_else(PoisonError::into_inner).push((prefix.to_string(), times));
    }

    /// Answer OpenAI edits with no more than `images` results.
    pub fn send_at_most(&self, images: u32) {
        self.state.at_most.store(images, std::sync::atomic::Ordering::Relaxed);
    }

    /// Answer OpenAI edits that ask for `model` as the service does for one it does not offer.
    pub fn reject_model(&self, model: &str) {
        self.state.rejected.lock().unwrap_or_else(PoisonError::into_inner).push(model.to_string());
    }

    /// Mark the pictures at `places` of every fal reply as filtered.
    pub fn flag(&self, places: &[usize]) {
        *self.state.flagged.lock().unwrap_or_else(PoisonError::into_inner) = places.to_vec();
    }

    /// Send the picture at `place` of the next OpenAI or fal reply unreadable.
    pub fn spoil_once(&self, place: usize) {
        self.state.spoiled.lock().unwrap_or_else(PoisonError::into_inner).push(place);
    }

    /// Answer the next fal request with `picture`, as it is.
    pub fn answer_next_with(&self, picture: Vec<u8>) {
        *self.state.instead.lock().unwrap_or_else(PoisonError::into_inner) = Some(picture);
    }

    /// End the next BFL job that is polled with `status` (moderated, failed), or the next fal one as completed with
    /// it as its error: it stays so.
    pub fn end_next(&self, status: &str) {
        self.state.ends.lock().unwrap_or_else(PoisonError::into_inner).0.push(status.to_string());
    }

    /// Answer reads of the next fal job's result with `status`, every time.
    pub fn refuse_result_next(&self, status: u16) {
        self.state.refusals.lock().unwrap_or_else(PoisonError::into_inner).0.push(status);
    }

    /// Requests seen so far.
    pub fn seen(&self) -> Vec<Seen> {
        self.state.seen.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

fn reply(s: &mut TcpStream, status: u16, ctype: &str, body: &[u8]) {
    let reason = match status {
        200 => "OK",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    };
    let _ = write!(s, "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    let _ = s.write_all(body);
}

fn reply_json(s: &mut TcpStream, status: u16, v: &Value) {
    reply(s, status, "application/json", v.to_string().as_bytes());
}

/// Decode the image/mask pair a request carries.
fn pair(img: &[u8], mask: &[u8], alpha_mask: bool) -> Option<(usize, usize, Vec<u8>, Vec<u8>)> {
    let (w, h, rgb) = png_decode_rgb(img).ok()?;
    let (mw, mh, v, a) = png_decode_mask(mask).ok()?;
    if (mw, mh) != (w, h) {
        return None;
    }
    // OpenAI: transparent = edit; others: white = edit
    let m: Vec<u8> = if alpha_mask {
        a?.iter().map(|a| if *a < 128 { 255 } else { 0 }).collect()
    } else {
        v.iter().map(|v| if *v >= 128 { 255 } else { 0 }).collect()
    };
    Some((w, h, rgb, m))
}

fn handle(mut s: TcpStream, st: &State) {
    let Ok(clone) = s.try_clone() else { return };
    let mut r = BufReader::new(clone);
    let mut first = String::new();
    if r.read_line(&mut first).is_err() {
        return;
    }
    let mut parts = first.split_whitespace();
    let (method, target) = (parts.next().unwrap_or_default().to_string(), parts.next().unwrap_or("/").to_string());
    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let mut l = String::new();
        if r.read_line(&mut l).unwrap_or(0) == 0 || l.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let header = |k: &str| headers.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let len: usize = header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0).min(80 * 1024 * 1024);
    let mut body = vec![0u8; len];
    if r.read_exact(&mut body).is_err() {
        return;
    }
    let path = target.split('?').next().unwrap_or("/").to_string();
    let query = target.split_once('?').map(|(_, q)| q.to_string()).unwrap_or_default();
    let presented = header("authorization").or_else(|| header("x-key"));
    let authorized = match &st.key {
        None => presented.is_some(),
        Some(k) => presented.is_some_and(|p| p == format!("Bearer {k}") || p == format!("Key {k}") || p == *k),
    };
    let mut seen = Seen { method: method.clone(), path: path.clone(), authorized, store_io: header("x-fal-store-io"), ..Default::default() };
    seen.lifecycle = header("x-fal-object-lifecycle-preference");
    seen.no_fallback = header("x-app-fal-disable-fallback");
    let record = |seen: Seen| st.seen.lock().unwrap_or_else(PoisonError::into_inner).push(seen);
    let drop_it = {
        let mut drops = st.drops.lock().unwrap_or_else(PoisonError::into_inner);
        match drops.iter_mut().find(|(p, n)| *n > 0 && path.starts_with(p.as_str())) {
            Some((_, n)) => {
                *n -= 1;
                true
            }
            None => false,
        }
    };
    if drop_it {
        record(seen);
        let _ = s.shutdown(std::net::Shutdown::Both);
        return;
    }
    // pre-signed result links carry no key
    if method == "GET" && path.starts_with("/mock/sample/") {
        record(seen);
        let id = path.trim_start_matches("/mock/sample/").trim_end_matches(".png");
        let got = match id.strip_suffix("-spoiled") {
            Some(_) => Some(b"spoiled".to_vec()),
            None => st.results.lock().unwrap_or_else(PoisonError::into_inner).get(id).and_then(|v| v.first().cloned()),
        };
        return match got {
            Some(picture) => reply(&mut s, 200, mime(&picture), &picture),
            None => reply_json(&mut s, 404, &json!({"detail": "not found"})),
        };
    }
    if !authorized {
        record(seen);
        return reply_json(&mut s, 401, &json!({"error": {"message": "Incorrect API key provided.", "code": "invalid_api_key"}}));
    }
    let id = format!("mock{:08}", st.next.fetch_add(1, Ordering::Relaxed));
    let fill = |w: usize, h: usize, rgb: &[u8], m: &[u8], var: u32| -> Vec<u8> {
        let out = (st.filler)(w, h, rgb, m, var);
        if out.len() == w * h * 3 { png_encode(w, h, 3, &out).unwrap_or_default() } else { Vec::new() }
    };
    match (method.as_str(), path.as_str()) {
        ("POST", "/v1/images/edits") => {
            let boundary = header("content-type").and_then(|c| c.split("boundary=").nth(1).map(str::to_string)).unwrap_or_default();
            let form = parse_multipart(&body, &boundary);
            seen.fields = form.iter().map(|p| p.name.clone()).collect();
            let text = |n: &str| form.iter().find(|p| p.name == n).and_then(|p| String::from_utf8(p.data.clone()).ok());
            seen.prompt = text("prompt");
            seen.model = text("model");
            if let Some(why) = OPENAI_EDIT.fault(&seen.fields) {
                record(seen);
                return reply_json(&mut s, 400, &json!({"error": {"message": why}}));
            }
            let get = |n: &str| form.iter().find(|p| p.name == n || p.name == format!("{n}[]")).map(|p| p.data.clone());
            let Some((w, h, rgb, m)) = get("image").zip(get("mask")).and_then(|(i, m)| pair(&i, &m, true)) else {
                record(seen);
                return reply_json(&mut s, 400, &json!({"error": {"message": "image and mask must be PNGs of the same size"}}));
            };
            seen.image = Some((w, h));
            seen.sum = Some(pixel_sum(&rgb, &m));
            let own = super::openai_model_override();
            let refused = seen
                .model
                .clone()
                .filter(|m| !openai_has(m, own.as_deref()) || st.rejected.lock().unwrap_or_else(PoisonError::into_inner).contains(m));
            record(seen);
            if let Some(m) = refused {
                return reply_json(
                    &mut s,
                    404,
                    &json!({"error": {"message": format!("The model '{m}' does not exist."), "code": "model_not_found"}}),
                );
            }
            let n: u32 = get("n").and_then(|v| String::from_utf8(v).ok()).and_then(|v| v.trim().parse().ok()).unwrap_or(1).clamp(1, 10);
            let n = match st.at_most.load(std::sync::atomic::Ordering::Relaxed) {
                0 => n,
                most => n.min(most),
            };
            // like the real endpoint: result has the requested size
            let size = get("size").and_then(|v| String::from_utf8(v).ok()).unwrap_or_else(|| "1024x1024".into());
            let (sw, sh) = size.split_once('x').and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?))).unwrap_or((w, h));
            let (rgb, m) = (resize_nearest(&rgb, w, h, sw, sh, 3), resize_nearest(&m, w, h, sw, sh, 1));
            let spoiled = std::mem::take(&mut *st.spoiled.lock().unwrap_or_else(PoisonError::into_inner));
            let data: Vec<Value> = (0..n)
                .map(|v| {
                    let png = if spoiled.contains(&(v as usize)) { b"spoiled".to_vec() } else { fill(sw, sh, &rgb, &m, v) };
                    json!({"b64_json": b64_encode(&png)})
                })
                .collect();
            reply_json(&mut s, 200, &json!({"created": 1, "data": data}))
        }
        ("POST", "/v1/flux-tools/erase-v1") | ("POST", "/v1/flux-2-pro") => {
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            seen.fields = v.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
            seen.prompt = v.get("prompt").and_then(Value::as_str).map(str::to_string);
            // FLUX.2 [pro] has no mask: the selection is the solid green the app painted into `input_image`
            let flux2 = path == "/v1/flux-2-pro";
            if let Some(why) = (if flux2 { BFL_FLUX2 } else { BFL_ERASE }).fault(&seen.fields) {
                record(seen);
                return reply_json(&mut s, 422, &json!({"detail": [{"loc": ["body"], "msg": why, "type": "value_error"}]}));
            }
            let decoded = if flux2 {
                v.get("input_image").and_then(Value::as_str).and_then(b64_decode).and_then(|i| png_decode_rgb(&i).ok()).map(|(w, h, rgb)| {
                    let m: Vec<u8> = rgb.as_chunks::<3>().0.iter().map(|p| if *p == [0, 255, 0] { 255 } else { 0 }).collect();
                    (w, h, rgb, m)
                })
            } else {
                let img = v.get("image").and_then(Value::as_str).and_then(b64_decode);
                let mask = v.get("mask").and_then(Value::as_str).and_then(b64_decode);
                img.zip(mask).and_then(|(i, m)| pair(&i, &m, false))
            };
            let Some((w, h, rgb, m)) = decoded else {
                record(seen);
                return reply_json(
                    &mut s,
                    422,
                    &json!({"detail": [{"loc": ["body", "image"], "msg": "invalid image or mask", "type": "value_error"}]}),
                );
            };
            seen.image = Some((w, h));
            seen.sum = Some(pixel_sum(&rgb, &m));
            record(seen);
            st.results
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(id.clone(), vec![fill(w, h, &rgb, &m, v.get("seed").and_then(Value::as_u64).map_or(0, |s| (s % 3) as u32))]);
            reply_json(&mut s, 200, &json!({"id": id, "polling_url": format!("{}/v1/get_result?id={id}", st.base)}))
        }
        ("GET", "/v1/get_result") => {
            record(seen);
            let id = query.split('&').find_map(|kv| kv.strip_prefix("id=")).unwrap_or_default().to_string();
            if let Some(status) = st.ended(&id) {
                reply_json(&mut s, 200, &json!({"id": id, "status": status}))
            } else if st.results.lock().unwrap_or_else(PoisonError::into_inner).contains_key(&id) {
                reply_json(&mut s, 200, &json!({"id": id, "status": "Ready", "result": {"sample": format!("{}/mock/sample/{id}.png", st.base)}}))
            } else {
                reply_json(&mut s, 200, &json!({"id": id, "status": "Task not found"}))
            }
        }
        ("POST", p) if p.starts_with("/fal-ai/") => {
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            seen.fields = v.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
            let shape = match p {
                "/fal-ai/flux-pro/v1/fill" => FAL_FILL,
                "/fal-ai/object-removal/mask" => FAL_REMOVE,
                _ => {
                    record(seen);
                    return reply_json(&mut s, 404, &json!({"detail": "Application not found"}));
                }
            };
            let model = v.get("model").and_then(Value::as_str);
            let fault = shape.fault(&seen.fields).or_else(|| model.filter(|m| !FAL_REMOVE_MODELS.contains(m)).map(|m| format!("no model `{m}`")));
            if let Some(why) = fault {
                record(seen);
                return reply_json(&mut s, 422, &json!({"detail": [{"msg": why}]}));
            }
            let img = v.get("image_url").and_then(Value::as_str).and_then(data_uri_bytes);
            let mask = v.get("mask_url").and_then(Value::as_str).and_then(data_uri_bytes);
            let Some((w, h, rgb, m)) = img.zip(mask).and_then(|(i, m)| pair(&i, &m, false)) else {
                record(seen);
                return reply_json(&mut s, 422, &json!({"detail": [{"msg": "invalid image_url or mask_url"}]}));
            };
            seen.image = Some((w, h));
            record(seen);
            let n = v.get("num_images").and_then(Value::as_u64).unwrap_or(1).clamp(1, 4) as u32;
            let instead = st.instead.lock().unwrap_or_else(PoisonError::into_inner).take();
            let pictures: Vec<Vec<u8>> = (0..n).map(|k| instead.clone().unwrap_or_else(|| fill(w, h, &rgb, &m, k))).collect();
            st.results.lock().unwrap_or_else(PoisonError::into_inner).insert(id.clone(), pictures);
            // only a request with `sync_mode` is answered with the picture itself; else with a link to it
            if v.get("sync_mode") != Some(&Value::Bool(true)) {
                st.hosted.lock().unwrap_or_else(PoisonError::into_inner).insert(id.clone());
            }
            let model = p.trim_start_matches('/');
            reply_json(
                &mut s,
                200,
                &json!({"request_id": id, "status_url": format!("{}/{model}/requests/{id}/status", st.base), "response_url": format!("{}/{model}/requests/{id}", st.base), "queue_position": 0}),
            )
        }
        ("GET", p) if p.starts_with("/fal-ai/") && p.contains("/requests/") => {
            record(seen);
            let rest = p.split("/requests/").nth(1).unwrap_or_default();
            let (id, status) = match rest.strip_suffix("/status") {
                Some(id) => (id.to_string(), true),
                None => (rest.to_string(), false),
            };
            let got = st.results.lock().unwrap_or_else(PoisonError::into_inner).get(&id).cloned();
            match (got, status) {
                (None, _) => reply_json(&mut s, 404, &json!({"detail": "Request not found"})),
                (Some(_), true) => {
                    let mut body = json!({"status": "COMPLETED", "request_id": id});
                    if let Some(why) = st.ended(&id) {
                        body["error"] = json!(why);
                    }
                    reply_json(&mut s, 200, &body)
                }
                (Some(_), false) if st.refused(&id).is_some() => {
                    let status = st.refused(&id).unwrap_or(422);
                    reply_json(&mut s, status, &json!({"detail": [{"msg": "this result cannot be given out"}]}))
                }
                (Some(pictures), false) => {
                    let spoiled = std::mem::take(&mut *st.spoiled.lock().unwrap_or_else(PoisonError::into_inner));
                    let flagged = st.flagged.lock().unwrap_or_else(PoisonError::into_inner).clone();
                    let hosted = st.hosted.lock().unwrap_or_else(PoisonError::into_inner).contains(&id);
                    let images: Vec<Value> = pictures
                        .iter()
                        .enumerate()
                        .map(|(k, p)| {
                            let spoil = spoiled.contains(&k);
                            let picture: &[u8] = if spoil { b"spoiled" } else { p };
                            let url = match hosted {
                                true => format!("{}/mock/sample/{id}{}.png", st.base, if spoil { "-spoiled" } else { "" }),
                                false => format!("data:{};base64,{}", mime(picture), b64_encode(picture)),
                            };
                            json!({"url": url, "content_type": mime(picture)})
                        })
                        .collect();
                    let flags: Vec<bool> = (0..images.len()).map(|k| flagged.contains(&k)).collect();
                    reply_json(&mut s, 200, &json!({"images": images, "has_nsfw_concepts": flags, "seed": 1}))
                }
            }
        }
        _ => {
            record(seen);
            reply_json(&mut s, 404, &json!({"detail": "Not Found"}))
        }
    }
}

/// The media type of a picture, by how it starts.
fn mime(picture: &[u8]) -> &'static str {
    if picture.starts_with(b"\xff\xd8\xff") { "image/jpeg" } else { "image/png" }
}

/// Nearest-neighbour resize of interleaved 8-bit pixels.
fn resize_nearest(src: &[u8], w: usize, h: usize, nw: usize, nh: usize, ch: usize) -> Vec<u8> {
    let mut out = vec![0u8; nw * nh * ch];
    for y in 0..nh {
        let sy = (y * h / nh.max(1)).min(h.saturating_sub(1));
        for x in 0..nw {
            let sx = (x * w / nw.max(1)).min(w.saturating_sub(1));
            for c in 0..ch {
                if let (Some(d), Some(s)) = (out.get_mut((y * nw + x) * ch + c), src.get((sy * w + sx) * ch + c)) {
                    *d = *s;
                }
            }
        }
    }
    out
}
