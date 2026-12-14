//! Bring-your-own-key generative fill providers (`docs/generative-fill.md`): each provider's
//! request/response shapes, costs, upload policies, and a client over [`lcc_net`] (pure-Rust
//! TLS).
//!
//! Nothing runs unattended: the engine calls [`generate`] only after the user clicked Generate and
//! accepted the provider's terms in the consent dialog. Requests carry only the context crop and
//! its mask. The key goes in the provider's own header and nowhere else: never logged, every error
//! passes [`redact`].
//! `<PREFIX>_GENFILL_MOCK` points at a local mock ([`mock`]) for tests/account-free trials; only
//! loopback addresses are accepted, so a key can't be sent elsewhere by mistake.

pub mod keys;
pub mod mock;
pub mod util;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use lcc_net::{Client, ClientConfig, Method, NetError, Stage, Url};
use serde_json::{Value, json};

use util::{Multipart, b64_decode, b64_encode, data_uri_bytes, png_decode_rgb, png_encode};

/// A provider the app can send a crop to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider {
    OpenAi,
    Stability,
    Bfl,
    Fal,
    /// FLUX.2 [klein] 4B on this computer ([`crate::local`]): no key, no upload, no cost.
    Local,
}

/// What a provider does with an upload, in plain words for the consent dialog.
#[derive(Clone, Copy, Debug)]
pub struct Policy {
    /// 1–2 sentences: retention, training, opt-outs.
    pub summary: &'static str,
    /// The provider's own page to read.
    pub url: &'static str,
    /// Uploads may train models unless the user opts out in their account.
    pub trains_by_default: bool,
    /// When this summary was checked against the provider's pages.
    pub checked: &'static str,
    /// What the provider puts in results marking them AI-made (provenance metadata, invisible
    /// watermarks), as far as it says. The app keeps only the filled pixels, so metadata (C2PA)
    /// never reaches the photo or exports; a watermark in the pixels may.
    pub provenance: &'static str,
}

/// Static facts about a provider.
#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub id: &'static str,
    pub name: &'static str,
    /// Model for Generative Fill (invents the prompt inside the selection).
    pub fill_model: &'static str,
    /// Model for Remove with no text (erases the selection).
    pub remove_model: &'static str,
    /// Model for Remove with text (instruction edit inside the selection); empty: the service has none and Remove with
    /// text is refused with a plain message, not sent to an inpainting model.
    pub edit_model: &'static str,
    /// Largest crop side sent at native resolution.
    pub max_side: u32,
    /// Accepted sizes if only some (crop is cut to one of these aspects).
    pub sizes: &'static [(u32, u32)],
    /// Results per request (more variations = more requests).
    pub per_request: u32,
    /// Approx. price per result, USD (dialog says "about").
    pub usd_per_image: f64,
    /// Where the user creates a key.
    pub key_url: &'static str,
    pub policy: Policy,
    /// Shown in the dialog before use.
    pub caveat: &'static str,
}

/// Every provider, this computer first.
pub const ALL: [Provider; 5] = [Provider::Local, Provider::OpenAi, Provider::Stability, Provider::Bfl, Provider::Fal];
/// The online services (a key, a consent, a price).
pub const SERVICES: [Provider; 4] = [Provider::OpenAi, Provider::Stability, Provider::Bfl, Provider::Fal];

impl Provider {
    pub fn from_id(id: &str) -> Option<Provider> {
        ALL.into_iter().find(|p| p.info().id == id)
    }

    pub fn info(self) -> &'static Info {
        match self {
            Provider::OpenAi => &OPENAI,
            Provider::Stability => &STABILITY,
            Provider::Bfl => &BFL,
            Provider::Fal => &FAL,
            Provider::Local => &LOCAL,
        }
    }

    /// Runs on this computer: no key, no consent, nothing sent or paid for.
    pub fn is_local(self) -> bool {
        self == Provider::Local
    }

    fn base(self) -> &'static str {
        match self {
            Provider::OpenAi => "https://api.openai.com",
            Provider::Stability => "https://api.stability.ai",
            Provider::Bfl => "https://api.bfl.ai",
            Provider::Fal => "https://queue.fal.run",
            Provider::Local => "http://127.0.0.1",
        }
    }

    /// Hosts a provider's follow-up URLs (polling, results) may point at.
    fn trusted_host(self, host: &str) -> bool {
        let under = |d: &str| host == d || host.ends_with(&format!(".{d}"));
        match self {
            Provider::OpenAi => under("openai.com"),
            Provider::Stability => under("stability.ai"),
            Provider::Bfl => under("bfl.ai"),
            Provider::Fal => under("fal.run") || under("fal.media") || under("fal.ai"),
            Provider::Local => false,
        }
    }
}

/// OpenAI's current image-editing model (developers.openai.com/api/docs/models/gpt-image-2.6-sunburst, checked
/// 2026-12-09). `gpt-image-2` is deprecated (shutdown 2027-02-10, replacement this or `…-flare`); `gpt-image-1.5` shut
/// down 2026-12-01.
const OPENAI_MODEL: &str = "gpt-image-2.6-sunburst";

/// FLUX.2 [klein] 4B through ONNX Runtime ([`crate::local`]).
const LOCAL: Info = Info {
    id: "local",
    name: "This computer (FLUX.2 klein)",
    fill_model: "FLUX.2 [klein] 4B",
    remove_model: "FLUX.2 [klein] 4B",
    edit_model: "FLUX.2 [klein] 4B",
    max_side: 1024,
    sizes: &[],
    per_request: 1,
    usd_per_image: 0.0,
    key_url: "",
    policy: Policy {
        summary: "Runs on this computer: nothing is sent anywhere and nothing is paid for. The model (about 6.7 GB) is downloaded once, in Settings ▸ AI Models.",
        url: "https://huggingface.co/black-forest-labs/FLUX.2-klein-4B",
        trains_by_default: false,
        checked: "2026-12-11",
        provenance: "",
    },
    caveat: "Fast with a graphics card that has about 8 GB of memory; on the processor alone a fill takes minutes. Smaller and less exact than the online services.",
};

const OPENAI: Info = Info {
    id: "openai",
    name: "OpenAI (GPT Image)",
    fill_model: OPENAI_MODEL,
    remove_model: OPENAI_MODEL,
    edit_model: OPENAI_MODEL,
    max_side: 1536,
    sizes: &[(1024, 1024), (1536, 1024), (1024, 1536)],
    per_request: 4,
    // medium quality, 1.5 MP crop: 1,616 input + 1,132 output tokens at $8 / $30 per million (measured 2026-12-09)
    usd_per_image: 0.05,
    key_url: "https://platform.openai.com/api-keys",
    policy: Policy {
        summary: "OpenAI does not use API data to train its models unless you opt in. It keeps request logs for up to 30 days to check for abuse, and may keep an image longer if its safety systems flag it (zero retention needs OpenAI's approval).",
        url: "https://developers.openai.com/api/docs/guides/your-data",
        trains_by_default: false,
        checked: "2026-10-14",
        provenance: "OpenAI says images from its API carry C2PA provenance metadata and an invisible SynthID watermark in the pixels.",
    },
    caveat: "The model redraws the whole crop; the app keeps only the area you painted. Your organisation may need to be verified to use GPT Image models.",
};

const STABILITY: Info = Info {
    id: "stability",
    name: "Stability AI (Inpaint / Erase)",
    fill_model: "stable-image/edit/inpaint",
    remove_model: "stable-image/edit/erase",
    edit_model: "",
    max_side: 3072,
    sizes: &[],
    per_request: 1,
    usd_per_image: 0.05,
    key_url: "https://platform.stability.ai/account/keys",
    policy: Policy {
        summary: "By default Stability AI may use what you send, and what it returns, to train its models. Turn this off in your Stability account (Account: \"Training: Improve the Model for Everyone\": No) before sending client photos. Stability does not publish how long it keeps uploads.",
        url: "https://stability.ai/privacy-center",
        trains_by_default: true,
        checked: "2026-10-14",
        provenance: "Stability's API documentation does not say; others report C2PA Content Credentials on images from its hosted service.",
    },
    caveat: "Turn off model training in your Stability account before sending client photos.",
};

/// Black Forest Labs' Generative Fill model. Docs (docs.bfl.ai, checked 2026-12-09) list no "FLUX.2 Fill"; FLUX.2 [pro]
/// takes no mask, so Fill and instruction edits send the crop with the selection painted solid green
/// ([`mark_selection`]) and keep only the pixels inside it.
const BFL_FILL_MODEL: &str = "flux-2-pro";

const BFL: Info = Info {
    id: "bfl",
    name: "Black Forest Labs (FLUX)",
    fill_model: BFL_FILL_MODEL,
    remove_model: "flux-tools/erase-v1",
    edit_model: "flux-2-pro",
    max_side: 2048,
    sizes: &[],
    per_request: 1,
    // FLUX.2 [pro]: $0.03 first MP + $0.015 per further MP, output and input picture: $0.075 for 1.5 MP
    usd_per_image: 0.08,
    key_url: "https://dashboard.bfl.ai/",
    policy: Policy {
        summary: "Black Forest Labs' API terms allow it to use what you send and receive to train its models, with no opt-out offered, and they do not allow photos of anyone under 18 or of identifiable people without their consent. Results are a link that expires after 10 minutes.",
        url: "https://bfl.ai/legal/flux-api-service-terms",
        trains_by_default: true,
        checked: "2026-10-14",
        provenance: "Black Forest Labs may embed C2PA Content Credentials in results, and its terms forbid removing them.",
    },
    caveat: "Not for photos of children, and only with consent from the people shown.",
};

const FAL: Info = Info {
    id: "fal",
    name: "fal.ai (FLUX Fill, object removal)",
    fill_model: "fal-ai/flux-pro/v1/fill",
    remove_model: "fal-ai/object-removal/mask",
    edit_model: "",
    max_side: 2048,
    sizes: &[],
    per_request: 4,
    usd_per_image: 0.06,
    key_url: "https://fal.ai/dashboard/keys",
    policy: Policy {
        summary: "The app asks fal not to store the request (X-Fal-Store-IO: 0) and to return the result inline; fal does not say whether it trains on uploads. The model maker's terms also apply: for FLUX, Black Forest Labs' (no photos of anyone under 18).",
        url: "https://fal.ai/docs/model-apis/data-retention",
        trains_by_default: false,
        checked: "2026-10-14",
        provenance: "Depends on the model; fal does not document it (FLUX: Black Forest Labs may embed C2PA Content Credentials).",
    },
    caveat: "FLUX models are under Black Forest Labs' terms: not for photos of children.",
};

/// Default provider (privacy terms, real mask, one synchronous call).
pub const DEFAULT: Provider = Provider::OpenAi;

/// Remove prompt used when the user gives none and the provider always wants one.
pub const REMOVE_PROMPT: &str = "Remove whatever is in the masked area and fill it with the background that would be behind it, matching the surrounding scene, light, grain and perspective exactly. Do not add any new object or person.";

/// What the user asked for; the tool decides, never the prompt-box words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Intent {
    /// Remove with no text: erase the selection, continue the background.
    #[default]
    Erase,
    /// Remove with text: instruction edit ("remove the red cup") inside the selection only.
    Edit,
    /// Generative Fill: invent the prompt ("add a tree") inside the selection.
    Fill,
}

impl Intent {
    pub fn id(self) -> &'static str {
        match self {
            Intent::Erase => "erase",
            Intent::Edit => "edit",
            Intent::Fill => "fill",
        }
    }

    pub fn from_id(id: &str) -> Option<Intent> {
        [Intent::Erase, Intent::Edit, Intent::Fill].into_iter().find(|i| i.id() == id)
    }

    /// Intent of Remove (`fill: false`) or Generative Fill (`fill: true`) with this prompt.
    pub fn of(fill: bool, prompt: &str) -> Intent {
        match (fill, prompt.trim().is_empty()) {
            (true, _) => Intent::Fill,
            (false, true) => Intent::Erase,
            (false, false) => Intent::Edit,
        }
    }
}

/// Remove-with-text instruction for picture+mask services (OpenAI).
fn edit_prompt(text: &str) -> String {
    format!(
        "Edit only the masked area of this photo and keep every other pixel exactly as it is. Instruction for the masked area: {text}. Where the instruction removes something, continue the background behind it. Match the surrounding scene, light, colour, grain and perspective. Do not add anything the instruction does not ask for."
    )
}

/// Generative Fill prompt for picture+mask services (OpenAI).
fn fill_prompt(text: &str) -> String {
    format!(
        "Inside the masked area only, add this to the photo: {text}. Make it look photographed in the same scene: match light direction, colour, grain, depth of field and perspective. Keep every other pixel exactly as it is."
    )
}

/// Maskless services (FLUX.2) get the crop with the selection painted solid green, plus these words.
fn marked_prompt(intent: Intent, text: &str) -> String {
    let task = match intent {
        Intent::Fill => format!(
            "Fill the green area with: {text}. Make it look photographed in the same scene: match light direction, colour, grain, depth of field and perspective."
        ),
        _ => format!(
            "Apply this instruction to the green area only: {text}. Where the instruction removes something, continue the background behind it. Match the surrounding scene, light, colour, grain and perspective."
        ),
    };
    format!(
        "Part of this photo is painted solid bright green. {task} Replace all of the green; no green may remain. Leave everything outside the green area exactly as it is."
    )
}

/// `rgb` with every selected pixel (`mask >= 128`) painted solid green (0, 255, 0).
pub fn mark_selection(rgb: &[u8], mask: &[u8]) -> Vec<u8> {
    let mut out = rgb.to_vec();
    for (px, m) in out.as_chunks_mut::<3>().0.iter_mut().zip(mask) {
        if *m >= 128 {
            px.copy_from_slice(&[0, 255, 0]);
        }
    }
    out
}

/// One generation request: an RGB crop, its mask (255 = fill), the prompt, how many results.
#[derive(Clone, Debug)]
pub struct Request {
    pub width: usize,
    pub height: usize,
    /// Interleaved 8-bit RGB (`width × height × 3`).
    pub rgb: Vec<u8>,
    /// `width × height`; 255 = generate, 0 = keep.
    pub mask: Vec<u8>,
    /// Empty with [`Intent::Erase`] (the provider's erase model where it has one).
    pub prompt: String,
    pub intent: Intent,
    pub variations: u32,
    pub seed: u64,
}

/// One result: interleaved 8-bit RGB, any size (caller fits it to the crop).
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
}

/// Why a generation failed, for the user.
#[derive(Clone, Debug, PartialEq)]
pub enum GenError {
    NoKey,
    Cancelled,
    /// Key refused (401/403).
    Unauthorized(String),
    /// Out of credits / payment needed (402).
    Payment(String),
    /// Too many requests (429).
    RateLimited(String),
    /// Provider refused the content (moderation).
    Refused(String),
    /// Network, timeouts, TLS.
    Network(String),
    /// Anything else the provider said.
    Provider(String),
    /// Generating on this computer failed (the model is missing, can't load, ran out of memory…).
    Local(String),
}

impl std::fmt::Display for GenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GenError::NoKey => write!(f, "no API key for this provider: add yours in Settings → Generative Fill"),
            GenError::Cancelled => write!(f, "cancelled"),
            GenError::Unauthorized(e) => write!(f, "the provider refused the API key: {e}"),
            GenError::Payment(e) => write!(f, "the provider asks for payment or credits: {e}"),
            GenError::RateLimited(e) => write!(f, "too many requests, try again in a minute: {e}"),
            GenError::Refused(e) => write!(f, "the provider declined to generate this: {e}"),
            GenError::Network(e) => write!(f, "could not reach the provider: {e}"),
            GenError::Provider(e) => write!(f, "the provider returned an error: {e}"),
            GenError::Local(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for GenError {}

/// `text` with every `secret` (and its first 12 chars, for truncated echoes) → `•••`. Keys < 6
/// chars are not searched for (they'd match words).
pub fn redact(text: &str, secret: &str) -> String {
    let secret = secret.trim();
    if secret.chars().count() < 6 {
        return text.to_string();
    }
    let mut out = text.replace(secret, "•••");
    let head: String = secret.chars().take(12).collect();
    if head.chars().count() >= 8 {
        out = out.replace(&head, "•••");
    }
    out
}

/// Where requests go: the provider, or a loopback mock (`<PREFIX>_GENFILL_MOCK`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    base: String,
    mock: bool,
}

impl Endpoint {
    /// The provider's own address.
    pub fn real(p: Provider) -> Endpoint {
        Endpoint { base: p.base().to_string(), mock: false }
    }

    /// Loopback mock server; anything but `http://127.0.0.1`, `[::1]` or `localhost` is refused.
    pub fn mock(base: &str) -> Result<Endpoint, String> {
        let u = Url::parse(base).map_err(|e| e.to_string())?;
        if !matches!(u.host.as_str(), "127.0.0.1" | "::1" | "localhost") {
            return Err("the generative-fill mock server must be on this machine (127.0.0.1)".into());
        }
        Ok(Endpoint { base: base.trim_end_matches('/').to_string(), mock: true })
    }

    /// `<PREFIX>_GENFILL_MOCK` if set (and local), else the provider.
    pub fn for_provider(p: Provider) -> Endpoint {
        match lcc_brand::env("GENFILL_MOCK") {
            Some(m) if !m.trim().is_empty() => Endpoint::mock(m.trim()).unwrap_or_else(|_| Endpoint::real(p)),
            _ => Endpoint::real(p),
        }
    }

    pub fn is_mock(&self) -> bool {
        self.mock
    }

    fn url(&self, path: &str) -> Result<Url, GenError> {
        Url::parse(&format!("{}{path}", self.base)).map_err(|e| GenError::Network(e.to_string()))
    }

    /// A follow-up URL the provider handed back, if it points somewhere it should.
    fn follow(&self, p: Provider, url: &str) -> Result<Url, GenError> {
        let u = Url::parse(url).map_err(|e| GenError::Provider(format!("unusable result address: {e}")))?;
        let ok = if self.mock { self.url("/").is_ok_and(|b| b.host == u.host && b.port == u.port) } else { u.tls && p.trusted_host(&u.host) };
        if !ok {
            return Err(GenError::Provider(format!("the provider pointed at an unexpected address ({})", u.display())));
        }
        Ok(u)
    }
}

/// Timeouts and cancellation for one generation.
pub struct Control<'a> {
    pub cancel: &'a AtomicBool,
    /// Longest wait for the next bytes (models can think a minute or two).
    pub stall: Duration,
    /// Longest whole generation (polling included).
    pub deadline: Duration,
    /// Requests the provider already accepted (and bills), kept across failures so a retry fetches
    /// their results instead of paying for new ones. `None`: not kept.
    pub accepted: Option<&'a Accepted>,
}

/// Accepted generations awaiting their results: `(provider, slot, addresses)`; slot = the request's
/// place in the generation (a variation); addresses are where to fetch the result (`{"polling"}`
/// BFL, `{"status", "response"}` fal). Synchronous providers (OpenAI, Stability) have none.
#[derive(Debug, Default)]
pub struct Accepted(Mutex<Vec<(Provider, u32, Value)>>);

impl Accepted {
    fn get(&self, p: Provider, slot: u32) -> Option<Value> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|(q, s, _)| *q == p && *s == slot).map(|(_, _, v)| v.clone())
    }

    fn put(&self, p: Provider, slot: u32, v: Value) {
        let mut l = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        l.retain(|(q, s, _)| !(*q == p && *s == slot));
        l.push((p, slot, v));
    }

    /// Accepted generations awaiting results.
    pub fn len(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Control<'_> {
    fn remember(&self, p: Provider, slot: u32, v: Value) {
        if let Some(a) = self.accepted {
            a.put(p, slot, v);
        }
    }

    fn accepted(&self, p: Provider, slot: u32) -> Option<Value> {
        self.accepted.and_then(|a| a.get(p, slot))
    }
}

/// Largest response read (base64 images of a few MP).
const MAX_RESPONSE: usize = 96 * 1024 * 1024;

/// Largest request body sent (a generative-fill upload is a few MB).
const MAX_REQUEST: usize = 64 * 1024 * 1024;

fn net(e: NetError, tries: u32) -> GenError {
    match e {
        NetError::Cancelled => GenError::Cancelled,
        NetError::TooLarge(n) => GenError::Network(format!("the reply is over {} MB", n >> 20)),
        e if tries > 1 => GenError::Network(format!(
            "{e} (tried {tries} times, each on a new connection; if this keeps happening, a VPN, proxy or antivirus that inspects secure connections may be in the way)"
        )),
        e => GenError::Network(e.to_string()),
    }
}

/// Tries for read requests (`GET`): a broken connection is followed by a new one.
const READ_TRIES: u32 = 3;

/// Send one request, read the whole reply: `(status, body)`; each try a new connection (never
/// reused). Failed GETs retry up to [`READ_TRIES`] times; a POST retrying a paid generation only
/// when it certainly never reached the provider (broke while sending, or the provider's TLS layer
/// refused it), so it is never paid for twice.
fn call(method: &str, url: &Url, headers: &[(&str, String)], body: Option<&[u8]>, ctl: &Control) -> Result<(u16, Vec<u8>), GenError> {
    let verb = match method {
        "GET" => Method::Get,
        "POST" => Method::Post,
        "PUT" => Method::Put,
        "DELETE" => Method::Delete,
        _ => return Err(GenError::Network(format!("unsupported request method {method}"))),
    };
    if body.is_some_and(|b| b.len() > MAX_REQUEST) {
        return Err(GenError::Network(format!("request body over {} MB", MAX_REQUEST >> 20)));
    }
    // no redirects: a provider's answer is read as it is
    let client = Client::new(ClientConfig {
        connect_timeout: Duration::from_secs(20),
        stall_timeout: ctl.stall,
        max_redirects: 0,
        max_body: MAX_RESPONSE as u64,
        ..ClientConfig::default()
    })
    .map_err(|e| net(e, 1))?;
    lcc_net::with_cancel(ctl.cancel, |flag| call_with(&client, verb, url, headers, body, ctl, &flag))
}

fn call_with(
    client: &Client,
    method: Method,
    url: &Url,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
    ctl: &Control,
    flag: &std::sync::Arc<AtomicBool>,
) -> Result<(u16, Vec<u8>), GenError> {
    let mut tries = 0u32;
    loop {
        tries += 1;
        let once = || -> Result<(u16, Vec<u8>), (NetError, Stage)> {
            let mut req = client.request(method, &url.to_string()).identity_encoding().cancel(flag.clone());
            for (k, v) in headers {
                req = req.header(k, v);
            }
            if let Some(b) = body {
                // (the caller names the Content-Type in `headers`)
                req = req.body("application/octet-stream", b.to_vec());
            }
            let r = req.send_staged()?;
            let status = r.status;
            let bytes = r.bytes().map_err(|e| (e, Stage::Receive))?;
            Ok((status, bytes))
        };
        let (e, stage) = match once() {
            Ok(r) => return Ok(r),
            Err(f) => f,
        };
        let again = lcc_net::transient(&e) && if method == Method::Get { tries < READ_TRIES } else { tries < 2 && lcc_net::not_delivered(&e, stage) };
        if !again {
            return Err(net(e, tries));
        }
        log::warn!("generative fill: {} {} failed ({e}); trying again on a new connection", method.as_str(), url.display());
        // backoff before the next try, cancellable
        let until = Instant::now() + Duration::from_millis(400 * u64::from(tries));
        while Instant::now() < until {
            if ctl.cancel.load(Ordering::Relaxed) {
                return Err(GenError::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

/// A provider's error body in a sentence (`message`/`error`/`detail`, else the body's start).
fn error_text(body: &[u8]) -> String {
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let pick = |v: &Value| -> Option<String> {
        for k in ["message", "error", "detail", "errors", "name"] {
            match v.get(k) {
                Some(Value::String(s)) => return Some(s.clone()),
                Some(Value::Object(o)) => {
                    if let Some(Value::String(s)) = o.get("message") {
                        return Some(s.clone());
                    }
                }
                Some(Value::Array(a)) => {
                    let s: Vec<String> = a.iter().filter_map(|e| e.get("msg").or(Some(e)).and_then(Value::as_str).map(str::to_string)).collect();
                    if !s.is_empty() {
                        return Some(s.join("; "));
                    }
                }
                _ => {}
            }
        }
        None
    };
    pick(&v).unwrap_or_else(|| String::from_utf8_lossy(body.get(..body.len().min(300)).unwrap_or_default()).into_owned()).chars().take(400).collect()
}

fn check_status(status: u16, body: &[u8]) -> Result<(), GenError> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    let text = error_text(body);
    let lower = text.to_ascii_lowercase();
    Err(match status {
        401 | 403 => GenError::Unauthorized(text),
        402 => GenError::Payment(text),
        429 => GenError::RateLimited(text),
        _ if lower.contains("moderat") || lower.contains("safety") || lower.contains("content_filtered") || lower.contains("nsfw") => {
            GenError::Refused(text)
        }
        _ => GenError::Provider(format!("{status}: {text}")),
    })
}

fn json_body(body: &[u8]) -> Result<Value, GenError> {
    serde_json::from_slice(body).map_err(|e| GenError::Provider(format!("unreadable reply: {e}")))
}

fn decode_png(bytes: &[u8]) -> Result<Image, GenError> {
    let (w, h, rgb) = png_decode_rgb(bytes).map_err(GenError::Provider)?;
    Ok(Image { width: w, height: h, rgb })
}

fn decode_b64_png(s: &str) -> Result<Image, GenError> {
    let bytes = b64_decode(s).ok_or_else(|| GenError::Provider("unreadable image data".into()))?;
    decode_png(&bytes)
}

/// The request's images as the provider wants them: (image PNG, mask PNG).
fn pngs(p: Provider, r: &Request) -> Result<(Vec<u8>, Vec<u8>), GenError> {
    let bad = |e: String| GenError::Provider(format!("could not encode the crop: {e}"));
    let image = png_encode(r.width, r.height, 3, &r.rgb).map_err(bad)?;
    let mask = match p {
        // OpenAI: RGBA PNG, transparent pixels = the ones to edit
        Provider::OpenAi => {
            let rgba: Vec<u8> = r.mask.iter().flat_map(|m| if *m >= 128 { [0, 0, 0, 0] } else { [0, 0, 0, 255] }).collect();
            png_encode(r.width, r.height, 4, &rgba).map_err(bad)?
        }
        // others: white = edit
        _ => {
            let grey: Vec<u8> = r.mask.iter().map(|m| if *m >= 128 { 255 } else { 0 }).collect();
            png_encode(r.width, r.height, 1, &grey).map_err(bad)?
        }
    };
    Ok((image, mask))
}

/// OpenAI `quality`: only the selection's pixels are kept, so the middle tier suffices for a crop.
const OPENAI_QUALITY: &str = "medium";

fn openai_size(w: usize, h: usize) -> &'static str {
    let a = w as f64 / h.max(1) as f64;
    if a > 1.2 {
        "1536x1024"
    } else if a < 1.0 / 1.2 {
        "1024x1536"
    } else {
        "1024x1024"
    }
}

/// Run one generation (module docs); results come back in the provider's sizes.
pub fn generate(p: Provider, key: &str, at: &Endpoint, r: &Request, ctl: &Control) -> Result<Vec<Image>, GenError> {
    if p.is_local() {
        return local(r, ctl);
    }
    let key = key.trim();
    if key.is_empty() {
        return Err(GenError::NoKey);
    }
    if r.width == 0 || r.height == 0 || r.width.checked_mul(r.height) != Some(r.mask.len()) || r.mask.len().checked_mul(3) != Some(r.rgb.len()) {
        return Err(GenError::Provider("the crop and its mask differ in size".into()));
    }
    let text = r.prompt.trim();
    match r.intent {
        Intent::Fill | Intent::Edit if text.is_empty() => {
            return Err(GenError::Provider(
                "write what to do first: Generative Fill needs a prompt, and so does Remove with an instruction (leave Remove empty to erase)".into(),
            ));
        }
        Intent::Edit if p.info().edit_model.is_empty() => {
            return Err(GenError::Provider(format!(
                "{} cannot follow a written instruction when removing: clear the text to erase the area, or choose OpenAI or Black Forest Labs",
                p.info().name
            )));
        }
        _ => {}
    }
    let n = r.variations.clamp(1, 8);
    let started = Instant::now();
    let out = match p {
        Provider::OpenAi => openai(key, at, r, n, ctl),
        Provider::Stability => (0..n).map(|i| stability(key, at, r, i, ctl)).collect(),
        Provider::Bfl => (0..n).map(|i| bfl(key, at, r, i, ctl, started)).collect(),
        Provider::Fal => fal(key, at, r, n, ctl, started),
        Provider::Local => local(r, ctl),
    };
    out.map_err(|e| match e {
        GenError::Unauthorized(t) => GenError::Unauthorized(redact(&t, key)),
        GenError::Payment(t) => GenError::Payment(redact(&t, key)),
        GenError::RateLimited(t) => GenError::RateLimited(redact(&t, key)),
        GenError::Refused(t) => GenError::Refused(redact(&t, key)),
        GenError::Network(t) => GenError::Network(redact(&t, key)),
        GenError::Provider(t) => GenError::Provider(redact(&t, key)),
        e => e,
    })
}

/// The models tried on OpenAI's edits endpoint, newest first (from OpenAI's image docs, 2026-12). `<PREFIX>_GENFILL_OPENAI_MODEL`
/// puts one of the user's own first. A model the account cannot use (retired, or no access) is answered with a 400 that
/// says it does not exist: the next one is tried.
pub const OPENAI_MODELS: [&str; 4] = [OPENAI_MODEL, "gpt-image-2.5-sunburst", "gpt-image-2", "gpt-image-1.5"];

thread_local! {
    /// Per thread: a generation runs start to finish on one thread, so another area's (or test's) note is never taken by mistake.
    static MODEL_NOTE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// What to tell the user after a generation that fell back to another model (taken once, on the thread that made it).
pub fn take_model_note() -> Option<String> {
    MODEL_NOTE.with(|n| n.borrow_mut().take())
}

/// Whether `e` is the provider saying the model is not there for this account.
fn model_unavailable(e: &GenError) -> bool {
    let GenError::Provider(t) = e else { return false };
    let lower = t.to_ascii_lowercase();
    (lower.starts_with("400") || lower.starts_with("404"))
        && lower.contains("model")
        && ["does not exist", "not found", "no access", "do not have access", "not available", "shut down", "deprecated"]
            .iter()
            .any(|w| lower.contains(w))
}

fn openai(key: &str, at: &Endpoint, r: &Request, n: u32, ctl: &Control) -> Result<Vec<Image>, GenError> {
    let mut models: Vec<String> =
        lcc_brand::env("GENFILL_OPENAI_MODEL").map(|m| m.trim().to_string()).filter(|m| !m.is_empty()).into_iter().collect();
    let first = match r.intent {
        Intent::Erase => OPENAI.remove_model,
        Intent::Edit => OPENAI.edit_model,
        Intent::Fill => OPENAI.fill_model,
    };
    for m in std::iter::once(first).chain(OPENAI_MODELS) {
        if !models.iter().any(|x| x == m) {
            models.push(m.to_string());
        }
    }
    let mut skipped: Vec<String> = Vec::new();
    for (k, model) in models.iter().enumerate() {
        match openai_with(model, key, at, r, n, ctl) {
            Ok(v) => {
                if !skipped.is_empty() {
                    let note = format!("OpenAI did not offer '{}' to your account, so '{model}' made this one.", skipped.join("', '"));
                    MODEL_NOTE.with(|n| *n.borrow_mut() = Some(note));
                }
                return Ok(v);
            }
            Err(e) if model_unavailable(&e) && k + 1 < models.len() => skipped.push(model.clone()),
            Err(e) => return Err(e),
        }
    }
    Err(GenError::Provider("no OpenAI image model could be used".into()))
}

fn openai_with(model: &str, key: &str, at: &Endpoint, r: &Request, n: u32, ctl: &Control) -> Result<Vec<Image>, GenError> {
    let (image, mask) = pngs(Provider::OpenAi, r)?;
    let prompt = match r.intent {
        Intent::Erase => REMOVE_PROMPT.to_string(),
        Intent::Edit => edit_prompt(r.prompt.trim()),
        Intent::Fill => fill_prompt(r.prompt.trim()),
    };
    let mut m = Multipart::new(r.seed);
    // no `input_fidelity`: the API refuses to change it for these models (all inputs are high fidelity)
    m.text("model", model)
        .text("prompt", &prompt)
        .text("n", &n.min(OPENAI.per_request).to_string())
        .text("size", openai_size(r.width, r.height))
        .text("quality", OPENAI_QUALITY)
        .text("output_format", "png")
        .file("image", "image.png", "image/png", &image)
        .file("mask", "mask.png", "image/png", &mask);
    let (ct, body) = m.finish();
    let mut out = Vec::new();
    // one request returns up to per_request images; loop until n
    while out.len() < n as usize {
        if ctl.cancel.load(Ordering::Relaxed) {
            return Err(GenError::Cancelled);
        }
        let (status, reply) = call(
            "POST",
            &at.url("/v1/images/edits")?,
            &[("Authorization", format!("Bearer {key}")), ("Content-Type", ct.clone())],
            Some(&body),
            ctl,
        )?;
        check_status(status, &reply)?;
        let v = json_body(&reply)?;
        let data = v.get("data").and_then(Value::as_array).ok_or_else(|| GenError::Provider("no images in the reply".into()))?;
        if data.is_empty() {
            return Err(GenError::Provider("no images in the reply".into()));
        }
        for d in data {
            let b = d.get("b64_json").and_then(Value::as_str).ok_or_else(|| GenError::Provider("an image without data".into()))?;
            out.push(decode_b64_png(b)?);
        }
    }
    out.truncate(n as usize);
    Ok(out)
}

fn stability(key: &str, at: &Endpoint, r: &Request, i: u32, ctl: &Control) -> Result<Image, GenError> {
    let (image, mask) = pngs(Provider::Stability, r)?;
    let erase = r.intent == Intent::Erase;
    let mut m = Multipart::new(r.seed ^ u64::from(i));
    m.file("image", "image.png", "image/png", &image)
        .file("mask", "mask.png", "image/png", &mask)
        .text("output_format", "png")
        .text("grow_mask", "3");
    if !erase {
        m.text("prompt", r.prompt.trim());
    }
    m.text("seed", &((r.seed.wrapping_add(u64::from(i))) % 4_294_967_294).to_string());
    let (ct, body) = m.finish();
    let path = if erase { "/v2beta/stable-image/edit/erase" } else { "/v2beta/stable-image/edit/inpaint" };
    let (status, reply) = call(
        "POST",
        &at.url(path)?,
        &[("Authorization", format!("Bearer {key}")), ("Content-Type", ct), ("Accept", "application/json".into())],
        Some(&body),
        ctl,
    )?;
    check_status(status, &reply)?;
    let v = json_body(&reply)?;
    if let Some(f) = v.get("finish_reason").and_then(Value::as_str)
        && f.eq_ignore_ascii_case("CONTENT_FILTERED")
    {
        return Err(GenError::Refused("the result was filtered".into()));
    }
    decode_b64_png(v.get("image").and_then(Value::as_str).ok_or_else(|| GenError::Provider("no image in the reply".into()))?)
}

/// Poll `url` (with `headers`) until `done` says the reply holds the result, at most until the deadline.
fn poll(
    url: &Url,
    headers: &[(&str, String)],
    ctl: &Control,
    started: Instant,
    done: impl Fn(&Value) -> Result<bool, GenError>,
) -> Result<Value, GenError> {
    let mut wait = Duration::from_millis(500);
    loop {
        if ctl.cancel.load(Ordering::Relaxed) {
            return Err(GenError::Cancelled);
        }
        if started.elapsed() > ctl.deadline {
            return Err(GenError::Network("the provider took too long".into()));
        }
        let (status, reply) = call("GET", url, headers, None, ctl)?;
        check_status(status, &reply)?;
        let v = json_body(&reply)?;
        if done(&v)? {
            return Ok(v);
        }
        // sleep in short steps so Cancel is quick
        let until = Instant::now() + wait;
        while Instant::now() < until {
            if ctl.cancel.load(Ordering::Relaxed) {
                return Err(GenError::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        wait = (wait * 3 / 2).min(Duration::from_secs(3));
    }
}

/// Download a result image (no key: pre-signed links), or read a data URI.
fn fetch_image(p: Provider, at: &Endpoint, url: &str, ctl: &Control) -> Result<Image, GenError> {
    if let Some(bytes) = data_uri_bytes(url) {
        return decode_png(&bytes);
    }
    let u = at.follow(p, url)?;
    let (status, bytes) = call("GET", &u, &[], None, ctl)?;
    check_status(status, &bytes)?;
    decode_png(&bytes)
}

fn bfl(key: &str, at: &Endpoint, r: &Request, i: u32, ctl: &Control, started: Instant) -> Result<Image, GenError> {
    let (image, mask) = pngs(Provider::Bfl, r)?;
    let seed = r.seed.wrapping_add(u64::from(i)) % 4_294_967_294;
    let (path, body) = match r.intent {
        Intent::Erase => (
            "/v1/flux-tools/erase-v1".to_string(),
            json!({"image": b64_encode(&image), "mask": b64_encode(&mask), "dilate_pixels": 4, "seed": seed, "output_format": "png", "safety_tolerance": 2}),
        ),
        // FLUX.2 [pro] has no mask field: crop with the selection painted green plus an instruction
        Intent::Edit | Intent::Fill => {
            let marked = png_encode(r.width, r.height, 3, &mark_selection(&r.rgb, &r.mask))
                .map_err(|e| GenError::Provider(format!("could not encode the crop: {e}")))?;
            let model = if r.intent == Intent::Fill { BFL.fill_model } else { BFL.edit_model };
            (
                format!("/v1/{model}"),
                json!({"prompt": marked_prompt(r.intent, r.prompt.trim()), "input_image": b64_encode(&marked), "seed": seed, "output_format": "png", "safety_tolerance": 2}),
            )
        }
    };
    let headers = [("x-key", key.to_string()), ("Content-Type", "application/json".to_string()), ("Accept", "application/json".to_string())];
    // reuse an accepted generation instead of paying twice
    let polling = match ctl.accepted(Provider::Bfl, i).and_then(|v| v.get("polling").and_then(Value::as_str).map(str::to_string)) {
        Some(p) => p,
        None => {
            let body = serde_json::to_vec(&body).map_err(|e| GenError::Provider(e.to_string()))?;
            let (status, reply) = call("POST", &at.url(&path)?, &headers, Some(&body), ctl)?;
            check_status(status, &reply)?;
            let v = json_body(&reply)?;
            let polling =
                v.get("polling_url").and_then(Value::as_str).ok_or_else(|| GenError::Provider("no polling address in the reply".into()))?.to_string();
            ctl.remember(Provider::Bfl, i, json!({"polling": polling}));
            polling
        }
    };
    let polling = at.follow(Provider::Bfl, &polling)?;
    let res = poll(&polling, &headers[..1], ctl, started, |v| match v.get("status").and_then(Value::as_str).unwrap_or_default() {
        "Ready" => Ok(true),
        "Pending" | "Reasoning" | "Generating" | "Queued" | "Task not found" => Ok(false),
        s if s.contains("Moderated") => Err(GenError::Refused(s.to_string())),
        s => Err(GenError::Provider(format!("status {s}"))),
    })?;
    let sample = res.pointer("/result/sample").and_then(Value::as_str).ok_or_else(|| GenError::Provider("no result image".into()))?;
    fetch_image(Provider::Bfl, at, sample, ctl)
}

fn fal(key: &str, at: &Endpoint, r: &Request, n: u32, ctl: &Control, started: Instant) -> Result<Vec<Image>, GenError> {
    let (image, mask) = pngs(Provider::Fal, r)?;
    let erase = r.intent == Intent::Erase;
    let (img_uri, mask_uri) = (format!("data:image/png;base64,{}", b64_encode(&image)), format!("data:image/png;base64,{}", b64_encode(&mask)));
    let headers = [
        ("Authorization", format!("Key {key}")),
        ("Content-Type", "application/json".to_string()),
        ("Accept", "application/json".to_string()),
        ("X-Fal-Store-IO", "0".to_string()),
    ];
    let one = |slot: u32, model: &str, body: Value| -> Result<Vec<Image>, GenError> {
        let addresses =
            |v: &Value| -> Option<(String, String)> { Some((v.get("status")?.as_str()?.to_string(), v.get("response")?.as_str()?.to_string())) };
        // reuse an accepted generation instead of paying twice
        let (status_url, response_url) = match ctl.accepted(Provider::Fal, slot).as_ref().and_then(addresses) {
            Some(a) => a,
            None => {
                let body = serde_json::to_vec(&body).map_err(|e| GenError::Provider(e.to_string()))?;
                let (status, reply) = call("POST", &at.url(&format!("/{model}"))?, &headers, Some(&body), ctl)?;
                check_status(status, &reply)?;
                let v = json_body(&reply)?;
                let status_url = v
                    .get("status_url")
                    .and_then(Value::as_str)
                    .ok_or_else(|| GenError::Provider("no status address in the reply".into()))?
                    .to_string();
                let response_url = v
                    .get("response_url")
                    .and_then(Value::as_str)
                    .ok_or_else(|| GenError::Provider("no result address in the reply".into()))?
                    .to_string();
                ctl.remember(Provider::Fal, slot, json!({"status": status_url, "response": response_url}));
                (status_url, response_url)
            }
        };
        let (su, ru) = (at.follow(Provider::Fal, &status_url)?, at.follow(Provider::Fal, &response_url)?);
        poll(&su, &headers[..1], ctl, started, |v| match v.get("status").and_then(Value::as_str).unwrap_or_default() {
            "COMPLETED" => Ok(true),
            "IN_QUEUE" | "IN_PROGRESS" => Ok(false),
            s => Err(GenError::Provider(format!("status {s}"))),
        })?;
        let (status, reply) = call("GET", &ru, &headers[..1], None, ctl)?;
        check_status(status, &reply)?;
        let v = json_body(&reply)?;
        if v.get("has_nsfw_concepts").and_then(Value::as_array).is_some_and(|a| a.iter().any(|b| b.as_bool() == Some(true))) {
            return Err(GenError::Refused("the result was filtered".into()));
        }
        let imgs: Vec<&str> = match v.get("images").and_then(Value::as_array) {
            Some(a) => a.iter().filter_map(|i| i.get("url").and_then(Value::as_str)).collect(),
            None => v.pointer("/image/url").and_then(Value::as_str).into_iter().collect(),
        };
        if imgs.is_empty() {
            return Err(GenError::Provider("no images in the reply".into()));
        }
        imgs.into_iter().map(|u| fetch_image(Provider::Fal, at, u, ctl)).collect()
    };
    if erase {
        let mut out = Vec::new();
        for slot in 0..n {
            out.extend(one(
                slot,
                FAL.remove_model,
                json!({"image_url": img_uri, "mask_url": mask_uri, "model": "best_quality", "mask_expansion": 4}),
            )?);
        }
        Ok(out)
    } else {
        one(
            0,
            FAL.fill_model,
            json!({"prompt": r.prompt.trim(), "image_url": img_uri, "mask_url": mask_uri, "num_images": n.min(FAL.per_request), "output_format": "png", "safety_tolerance": "2", "sync_mode": true, "seed": r.seed % 4_294_967_294}),
        )
    }
}

/// [`Provider::Local`]: the model on this computer, where this build has it.
fn local(r: &Request, ctl: &Control) -> Result<Vec<Image>, GenError> {
    #[cfg(feature = "local")]
    {
        crate::local::generate(r, ctl.cancel, &|_, _| {})
    }
    #[cfg(not(feature = "local"))]
    {
        let _ = (r, ctl);
        Err(GenError::Local("this build can't generate on this computer".into()))
    }
}

/// Requests a generation of `variations` results takes with `p` (cost estimate).
pub fn requests_for(p: Provider, variations: u32, remove: bool) -> u32 {
    let n = variations.clamp(1, 8);
    match p {
        Provider::OpenAi => n.div_ceil(OPENAI.per_request),
        Provider::Fal if !remove => n.div_ceil(FAL.per_request),
        _ => n,
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_hostile;
