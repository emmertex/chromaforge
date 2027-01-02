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
use std::time::{Duration, Instant};

use lcc_net::{Client, ClientConfig, Method, NetError, Stage, Url};
use serde_json::{Value, json};

use util::{Multipart, b64_decode, b64_encode, data_uri_bytes, picture_decode_rgb, png_encode};

/// A provider the app can send a crop to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider {
    OpenAi,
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
    /// Whether uploads may train models unless the user opts out in their account.
    pub training: Training,
    /// When this summary was checked against the provider's pages.
    pub checked: &'static str,
    /// What the provider puts in results marking them AI-made (provenance metadata, invisible
    /// watermarks), as far as it says. The app keeps only the filled pixels, so metadata (C2PA)
    /// never reaches the photo or exports; a watermark in the pixels may.
    pub provenance: &'static str,
}

/// What a provider says about training its models on what it is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Training {
    Yes,
    No,
    /// Its pages do not say.
    NotStated,
}

impl Training {
    /// `true`, `false`, or `None` where the provider does not say.
    pub fn known(self) -> Option<bool> {
        match self {
            Training::Yes => Some(true),
            Training::No => Some(false),
            Training::NotStated => None,
        }
    }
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
    /// Where the user creates a key.
    pub key_url: &'static str,
    pub policy: Policy,
    /// Shown in the dialog before use.
    pub caveat: &'static str,
}

/// Every provider, this computer first.
pub const ALL: [Provider; 4] = [Provider::Local, Provider::OpenAi, Provider::Bfl, Provider::Fal];
/// The online services (a key, a consent, a price).
pub const SERVICES: [Provider; 3] = [Provider::OpenAi, Provider::Bfl, Provider::Fal];

impl Provider {
    pub fn from_id(id: &str) -> Option<Provider> {
        ALL.into_iter().find(|p| p.info().id == id)
    }

    /// [`Provider::from_id`] for a name a person or a script gave: the error says whether the service was retired
    /// or never existed.
    pub fn parse(id: &str) -> Result<Provider, String> {
        if let Some(p) = Provider::from_id(id) {
            return Ok(p);
        }
        if let Some(gone) = crate::retired(id) {
            return Err(gone.why.to_string());
        }
        let ids: Vec<&str> = ALL.iter().map(|p| p.info().id).collect();
        Err(format!("unknown provider `{id}` (one of {})", ids.join(", ")))
    }

    pub fn info(self) -> &'static Info {
        match self {
            Provider::OpenAi => &OPENAI,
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
    name: lcc_brand::msgid("This computer (FLUX.2 klein)"),
    fill_model: "FLUX.2 [klein] 4B",
    remove_model: "FLUX.2 [klein] 4B",
    edit_model: "FLUX.2 [klein] 4B",
    max_side: 1024,
    sizes: &[],
    per_request: 1,
    key_url: "",
    policy: Policy {
        summary: lcc_brand::msgid(
            "Runs on this computer: nothing is sent anywhere and nothing is paid for. The model (about 6.7 GB) is downloaded once, in Settings ▸ AI Models.",
        ),
        url: "https://huggingface.co/black-forest-labs/FLUX.2-klein-4B",
        training: Training::No,
        checked: "2026-12-11",
        provenance: "",
    },
    caveat: lcc_brand::msgid(
        "Fast with a graphics card that has about 8 GB of memory; on the processor alone a fill takes minutes. Smaller and less exact than the online services.",
    ),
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
    key_url: "https://platform.openai.com/api-keys",
    policy: Policy {
        summary: lcc_brand::msgid(
            "OpenAI does not use API data to train its models unless you opt in. It keeps request logs for up to 30 days to check for abuse, and may keep an image longer if its safety systems flag it (zero retention needs OpenAI's approval).",
        ),
        url: "https://developers.openai.com/api/docs/guides/your-data",
        training: Training::No,
        checked: "2026-10-14",
        provenance: lcc_brand::msgid(
            "OpenAI says images from its API carry C2PA provenance metadata and an invisible SynthID watermark in the pixels.",
        ),
    },
    caveat: lcc_brand::msgid(
        "The model redraws the whole crop; the app keeps only the area you painted. Your organisation may need to be verified to use GPT Image models.",
    ),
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
    key_url: "https://dashboard.bfl.ai/",
    policy: Policy {
        summary: lcc_brand::msgid(
            "Black Forest Labs' API terms allow it to use what you send and receive to train its models, with no opt-out offered, and they do not allow photos of anyone under 18 or of identifiable people without their consent. Results are a link that expires after 10 minutes.",
        ),
        url: "https://bfl.ai/legal/flux-api-service-terms",
        training: Training::Yes,
        checked: "2026-10-14",
        provenance: lcc_brand::msgid("Black Forest Labs may embed C2PA Content Credentials in results, and its terms forbid removing them."),
    },
    caveat: lcc_brand::msgid("Not for photos of children, and only with consent from the people shown."),
};

const FAL: Info = Info {
    id: "fal",
    name: lcc_brand::msgid("fal.ai (FLUX Fill, object removal)"),
    fill_model: "fal-ai/flux-pro/v1/fill",
    remove_model: "fal-ai/object-removal/mask",
    edit_model: "",
    max_side: 2048,
    sizes: &[],
    per_request: 4,
    key_url: "https://fal.ai/dashboard/keys",
    policy: Policy {
        summary: lcc_brand::msgid(
            "The app asks fal not to keep the request in its history (X-Fal-Store-IO: 0), to return what Generate makes directly, and to delete the pictures it hosts after 24 hours; until then anyone with the address of a result of Remove or Fill Edges may be able to open it. fal does not say whether it trains on uploads. The model maker's terms also apply: for FLUX, Black Forest Labs' (no photos of anyone under 18).",
        ),
        url: "https://fal.ai/docs/model-apis/data-retention",
        training: Training::NotStated,
        checked: "2027-01-01",
        provenance: lcc_brand::msgid("Depends on the model; fal does not document it (FLUX: Black Forest Labs may embed C2PA Content Credentials)."),
    },
    caveat: lcc_brand::msgid("FLUX models are under Black Forest Labs' terms: not for photos of children."),
};

/// When the price formulas below were read from the services' own pricing pages.
pub const PRICES_CHECKED: &str = "2026-12-27";

/// OpenAI: image input and output, USD per million tokens.
const OPENAI_USD_PER_MILLION: (f64, f64) = (8.0, 30.0);
/// OpenAI: tokens of a request's input (1.5 MP crop, measured 2026-12-09).
const OPENAI_INPUT_TOKENS: f64 = 1616.0;
/// OpenAI: output tokens of one medium-quality result, square and otherwise, from the image guide's cost table. Those
/// of the dearest model in [`OPENAI_MODELS`] (`gpt-image-2`): which one answers is only known afterwards.
const OPENAI_OUTPUT_TOKENS: (f64, f64) = (1756.0, 1372.0);

/// What a generation is expected to cost.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Price {
    pub usd: f64,
    /// The service's formula leaves something open: it costs this or less.
    pub upper_bound: bool,
}

/// The price of `images` results for one area sent at `input` px and returned at `output` px, from the service's
/// published formula ([`PRICES_CHECKED`]). `None`: not known (a model of the user's own).
pub fn price(p: Provider, intent: Intent, input: (usize, usize), output: (usize, usize), images: u32) -> Option<Price> {
    price_for(openai_model_override().is_some(), p, intent, input, output, images)
}

fn price_for(own_model: bool, p: Provider, intent: Intent, input: (usize, usize), output: (usize, usize), images: u32) -> Option<Price> {
    // whole megapixels, rounded up, at least one
    let mp = |(w, h): (usize, usize), px: u64| (w as u64).saturating_mul(h as u64).div_ceil(px).max(1) as f64;
    let n = f64::from(images);
    let erase = intent == Intent::Erase;
    let at_most = |usd| Some(Price { usd, upper_bound: true });
    let about = |usd| Some(Price { usd, upper_bound: false });
    match p {
        Provider::Local => about(0.0),
        Provider::OpenAi if own_model => None,
        Provider::OpenAi => {
            let requests = f64::from(images.div_ceil(OPENAI.per_request));
            let (usd_in, usd_out) = OPENAI_USD_PER_MILLION;
            let (square, other) = OPENAI_OUTPUT_TOKENS;
            let tokens_out = if output.0 == output.1 { square } else { other };
            about((requests * OPENAI_INPUT_TOKENS * usd_in + n * tokens_out * usd_out) / 1e6)
        }
        // megapixels of 2^20 px, input and output rounded up separately
        Provider::Bfl => {
            let (first, further, reference) = if erase { (0.03, 0.004, 0.004) } else { (0.03, 0.015, 0.015) };
            let usd = n * (first + further * (mp(output, 1 << 20) - 1.0) + reference * mp(input, 1 << 20));
            if erase { at_most(usd) } else { about(usd) }
        }
        // fal does not say which megapixel: 10^6 px is the dearer reading
        Provider::Fal if erase => about(0.024 * n),
        Provider::Fal => at_most(0.05 * mp(output, 1_000_000) * n),
    }
}

/// The OpenAI model the user put first, if any.
fn openai_model_override() -> Option<String> {
    lcc_brand::env("GENFILL_OPENAI_MODEL").map(|m| m.trim().to_string()).filter(|m| !m.is_empty())
}

/// The results to ask `p` for when the person wants `asked`. fal's object removal takes no seed, so more requests would
/// be paid for the same picture.
pub fn variations_for(p: Provider, intent: Intent, asked: u32) -> u32 {
    let most = if p == Provider::Fal && intent == Intent::Erase { 1 } else { 8 };
    asked.clamp(1, most)
}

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

/// Maskless models (FLUX.2 as a service, and on this computer) get the crop with the selection painted solid green,
/// plus these words. The one builder of them.
pub(crate) fn marked_prompt(intent: Intent, text: &str) -> String {
    let text = text.trim();
    let task = match intent {
        Intent::Erase => "Remove the green area: fill it with the background that would be behind it, matching the surrounding scene, light, colour, grain and perspective. Do not add any new object or person.".to_string(),
        Intent::Fill => format!(
            "Fill the green area with: {text}. Make it look photographed in the same scene: match light direction, colour, grain, depth of field and perspective."
        ),
        Intent::Edit => format!(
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
    /// Key refused (401).
    Unauthorized(String),
    /// The key was taken but the request is not allowed (403): often the account may not use the model.
    NoAccess(String),
    /// The service says the model is not there for this account.
    NoModel(String),
    /// Out of credits / payment needed (402).
    Payment(String),
    /// Too many requests (429).
    RateLimited(String),
    /// Provider refused the content (moderation).
    Refused(String),
    /// Network, timeouts, TLS.
    Network(String),
    /// The service failed this one request (a server error, or a task it reports as failed): the next one may work.
    Failed(String),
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
            GenError::NoAccess(e) => {
                write!(f, "the provider did not allow this: the account may not be able to use this model (also check the key): {e}")
            }
            GenError::NoModel(e) => write!(f, "the provider does not offer this model to your account: {e}"),
            GenError::Payment(e) => write!(f, "the provider asks for payment or credits: {e}"),
            GenError::RateLimited(e) => write!(f, "too many requests, try again in a minute: {e}"),
            GenError::Refused(e) => write!(f, "the provider declined to generate this: {e}"),
            GenError::Network(e) => write!(f, "could not reach the provider: {e}"),
            GenError::Failed(e) | GenError::Provider(e) => write!(f, "the provider returned an error: {e}"),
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

    /// The mock `<PREFIX>_GENFILL_MOCK` names, or the provider when it is unset or blank. A value that can't be used is
    /// an error: whoever set it did not mean the paid service.
    pub fn resolve(p: Provider) -> Result<Endpoint, String> {
        if p.is_local() {
            return Ok(Endpoint::real(p));
        }
        let (var, value) = match lcc_brand::env_os_named("GENFILL_MOCK") {
            Some((var, value)) => (var, Some(value)),
            None => (lcc_brand::env_var("GENFILL_MOCK"), None),
        };
        Endpoint::from_setting(p, &var, value.as_deref())
    }

    /// [`Endpoint::resolve`] for the variable's value.
    fn from_setting(p: Provider, var: &str, value: Option<&std::ffi::OsStr>) -> Result<Endpoint, String> {
        let unusable = |why: &str| format!("{var} is set to something the app can't use ({why}): unset it, or point it at http://127.0.0.1:<port>");
        let Some(value) = value else { return Ok(Endpoint::real(p)) };
        match value.to_str().map(str::trim) {
            Some("") => Ok(Endpoint::real(p)),
            Some(v) => Endpoint::mock(v).map_err(|e| unusable(&e)),
            None => Err(unusable("it is not text")),
        }
    }

    /// The server requests are sent to, as shown to the user before a send.
    pub fn base(&self) -> &str {
        &self.base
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
    /// Where each paid request's life is written down. `None`: nowhere (nothing is billed, or a test).
    pub journal: Option<&'a dyn Journal>,
}

/// Whether a request that failed was billed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Billed {
    /// It was not delivered, or was turned away before anything was generated.
    No,
    /// The service reported a finished generation.
    Yes,
    Unknown,
}

/// What each paid request is told to, one request (`slot`, its place in the generation) at a time. Called on the
/// thread that makes the requests, in this order: [`Self::sending`], then [`Self::failed`], or [`Self::accepted`]
/// (services that answer with an address), [`Self::replied`], [`Self::picture`] for each and [`Self::received`].
/// [`Self::failed`] comes last instead of `received` when no picture can be taken from the reply.
pub trait Journal: Sync {
    /// Before request `slot` is posted. An error: it is not posted.
    fn sending(&self, slot: u32, model: &str) -> Result<(), String>;
    /// The service took it: `addresses` says where its result will be (`{"polling"}` BFL, `{"status", "response"}`
    /// fal), the form [`fetch_result`] takes.
    fn accepted(&self, slot: u32, addresses: &Value);
    /// The reply that holds its result, whole, before anything reads it.
    fn replied(&self, slot: u32, reply: &[u8]);
    /// Picture `k` of it, as the bytes the service sent, before it is decoded.
    fn picture(&self, slot: u32, k: u32, bytes: &[u8]);
    /// Every picture it made is here.
    fn received(&self, slot: u32);
    /// It is over without a result. `error` holds no key.
    fn failed(&self, slot: u32, error: &GenError, billed: Billed);
    /// The service no longer has it.
    fn gone(&self, slot: u32);
}

impl Control<'_> {
    fn journal(&self, f: impl FnOnce(&dyn Journal)) {
        if let Some(j) = self.journal {
            f(j);
        }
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

/// A request that carries no picture and costs nothing (`GET`, `PUT`, `DELETE`); a generation goes through
/// [`call_post`].
fn call(method: &str, url: &Url, headers: &[(&str, String)], body: Option<&[u8]>, ctl: &Control) -> Result<(u16, Vec<u8>), GenError> {
    let verb = match method {
        "GET" => Method::Get,
        "PUT" => Method::Put,
        "DELETE" => Method::Delete,
        _ => return Err(GenError::Network(format!("unsupported request method {method}"))),
    };
    send(verb, url, headers, body, ctl, None).map_err(|(e, _)| e)
}

/// Post one generation. `may_post` was asked for the first try by the caller and is asked again before a second one;
/// `abort_unsent` breaks off a try that has not fully left.
fn call_post(url: &Url, headers: &[(&str, String)], body: &[u8], ctl: &Control, post: &Posting) -> Result<(u16, Vec<u8>), Unanswered> {
    send(Method::Post, url, headers, Some(body), ctl, Some(post))
}

/// A request without a reply: why, and whether it may have reached the service.
type Unanswered = (GenError, bool);

/// Send one request, read the whole reply: `(status, body)`; each try a new connection (never
/// reused). Failed GETs retry up to [`READ_TRIES`] times; a POST retrying a paid generation only
/// when it certainly never reached the provider (broke while sending, or the provider's TLS layer
/// refused it), so it is never paid for twice, and only if `may_post` still says yes.
fn send(
    verb: Method,
    url: &Url,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
    ctl: &Control,
    post: Option<&Posting>,
) -> Result<(u16, Vec<u8>), Unanswered> {
    if body.is_some_and(|b| b.len() > MAX_REQUEST) {
        return Err((GenError::Network(format!("request body over {} MB", MAX_REQUEST >> 20)), false));
    }
    // no redirects: a provider's answer is read as it is
    let client = Client::new(ClientConfig {
        connect_timeout: Duration::from_secs(20),
        stall_timeout: ctl.stall,
        max_redirects: 0,
        max_body: MAX_RESPONSE as u64,
        ..ClientConfig::default()
    })
    .map_err(|e| (net(e, 1), false))?;
    let run = |unsent: Option<(&std::sync::Arc<AtomicBool>, &dyn Fn() -> bool)>| {
        lcc_net::with_cancel(ctl.cancel, |flag| call_with(&client, verb, url, headers, body, ctl, &flag, unsent))
    };
    match post {
        Some(p) => lcc_net::with_cancel(p.abort_unsent, |stop| run(Some((&stop, p.may_post)))),
        None => run(None),
    }
}

#[allow(clippy::too_many_arguments)]
fn call_with(
    client: &Client,
    method: Method,
    url: &Url,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
    ctl: &Control,
    flag: &std::sync::Arc<AtomicBool>,
    // a generation's: the flag that breaks off an unfinished upload, and the question before a second try
    post: Option<(&std::sync::Arc<AtomicBool>, &dyn Fn() -> bool)>,
) -> Result<(u16, Vec<u8>), Unanswered> {
    let mut tries = 0u32;
    loop {
        tries += 1;
        let once = || -> Result<(u16, Vec<u8>), (NetError, Stage)> {
            let mut req = client.request(method, &url.to_string()).identity_encoding().cancel(flag.clone());
            if let Some((stop, _)) = post {
                req = req.abort_unsent(stop.clone());
            }
            for (k, v) in headers {
                // the two headers a key travels in are marked, so nothing logs or forwards them
                req = if matches!(*k, "Authorization" | "x-key") { req.secret_header(k, v) } else { req.header(k, v) };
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
            // (a POST broken off by Cancel had not fully left: nothing else cancels one)
            let delivered = !(lcc_net::not_delivered(&e, stage) || matches!(e, NetError::Cancelled));
            return Err((net(e, tries), delivered));
        }
        log::warn!("generative fill: {} {} failed ({e}); trying again on a new connection", method.as_str(), url.display());
        // backoff before the next try, cancellable
        let until = Instant::now() + Duration::from_millis(400 * u64::from(tries));
        while Instant::now() < until {
            if ctl.cancel.load(Ordering::Relaxed) {
                return Err((GenError::Cancelled, false));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        // a second POST is a second send: it is asked for like the first
        if method == Method::Post && !post.is_some_and(|(_, may_post)| may_post()) {
            return Err((GenError::Cancelled, false));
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
    let bare = || {
        let s: Vec<&str> = v.as_array()?.iter().filter_map(|e| e.get("msg").and_then(Value::as_str)).collect();
        (!s.is_empty()).then(|| s.join("; "))
    };
    pick(&v)
        .or_else(bare)
        .unwrap_or_else(|| String::from_utf8_lossy(body.get(..body.len().min(300)).unwrap_or_default()).into_owned())
        .chars()
        .take(400)
        .collect()
}

/// What a service's error reply says in its typed fields. Its message text is only ever shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    Moderated,
    NoModel,
    OutOfCredit,
}

fn typed_reason(p: Provider, v: &Value) -> Option<Reason> {
    let text = |v: &Value, at: &str| v.pointer(at).and_then(Value::as_str).map(str::to_string);
    match p {
        // `error.code`, with `error.type` for a quota
        Provider::OpenAi => match text(v, "/error/code").as_deref() {
            Some("moderation_blocked" | "content_policy_violation") => Some(Reason::Moderated),
            Some("model_not_found") => Some(Reason::NoModel),
            Some("insufficient_quota" | "credit_balance_exhausted" | "billing_hard_limit_reached") => Some(Reason::OutOfCredit),
            _ => (text(v, "/error/type").as_deref() == Some("insufficient_quota")).then_some(Reason::OutOfCredit),
        },
        // `detail: [{type}]`; fal's error page shows the same array both under `detail` and bare
        Provider::Fal => v
            .get("detail")
            .unwrap_or(v)
            .as_array()
            .is_some_and(|d| d.iter().any(|e| e.get("type").and_then(Value::as_str) == Some("content_policy_violation")))
            .then_some(Reason::Moderated),
        // (moderation is a task status there, not an error reply)
        Provider::Bfl | Provider::Local => None,
    }
}

/// A reply from `p`'s API (a request with the key).
fn check_status(p: Provider, status: u16, body: &[u8]) -> Result<(), GenError> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let text = error_text(body);
    Err(match (typed_reason(p, &v), status) {
        (Some(Reason::Moderated), _) => GenError::Refused(text),
        (Some(Reason::NoModel), _) => GenError::NoModel(text),
        (Some(Reason::OutOfCredit), _) => GenError::Payment(text),
        (None, 401) => GenError::Unauthorized(text),
        (None, 402) => GenError::Payment(text),
        // fal answers 403 for a locked account or an empty balance
        (None, 403) if p == Provider::Fal => GenError::Payment(text),
        (None, 403) => GenError::NoAccess(text),
        (None, 429) => GenError::RateLimited(text),
        (None, 500..=599) => GenError::Failed(format!("{status}: {text}")),
        (None, _) => GenError::Provider(format!("{status}: {text}")),
    })
}

/// Whether a request `p` answered with an error was billed. Anything not surely turned away is unknown.
fn billed_of(p: Provider, status: u16, body: &[u8]) -> Billed {
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let reason = typed_reason(p, &v);
    // (a moderation refusal may be billed whatever its status)
    if reason == Some(Reason::Moderated) {
        return Billed::Unknown;
    }
    let turned_away = match status {
        401..=403 => true,
        400 => p == Provider::OpenAi && v.pointer("/error/type").and_then(Value::as_str) == Some("invalid_request_error"),
        404 => reason == Some(Reason::NoModel),
        429 => p == Provider::OpenAi,
        500..=599 => p == Provider::Fal,
        _ => false,
    };
    if turned_away { Billed::No } else { Billed::Unknown }
}

/// Post request `slot`: asked for, written down, then sent. The reply's body when it says yes.
#[allow(clippy::too_many_arguments)]
fn post_once(
    p: Provider,
    slot: u32,
    model: &str,
    key: &str,
    url: &Url,
    headers: &[(&str, String)],
    body: &[u8],
    ctl: &Control,
    post: &Posting,
) -> Result<Vec<u8>, GenError> {
    if !(post.may_post)() {
        return Err(GenError::Cancelled);
    }
    if let Some(j) = ctl.journal {
        j.sending(slot, model).map_err(|e| GenError::Provider(format!("the request could not be recorded, so it was not sent: {e}")))?;
    }
    let fail = |e: GenError, billed: Billed| {
        ctl.journal(|j| j.failed(slot, &redacted(e.clone(), key), billed));
        e
    };
    match call_post(url, headers, body, ctl, post) {
        Err((e, delivered)) => Err(fail(e, if delivered { Billed::Unknown } else { Billed::No })),
        Ok((status, reply)) => match check_status(p, status, &reply) {
            Err(e) => Err(fail(e, billed_of(p, status, &reply))),
            Ok(()) => Ok(reply),
        },
    }
}

/// A reply to a download (no key sent): nothing it says is about the account.
fn check_download(status: u16, body: &[u8]) -> Result<(), GenError> {
    if (200..300).contains(&status) { Ok(()) } else { Err(GenError::Provider(format!("{status}: {}", error_text(body)))) }
}

fn json_body(body: &[u8]) -> Result<Value, GenError> {
    serde_json::from_slice(body).map_err(|e| GenError::Provider(format!("unreadable reply: {e}")))
}

fn decode_picture(bytes: &[u8]) -> Result<Image, GenError> {
    let (w, h, rgb) = picture_decode_rgb(bytes).map_err(GenError::Provider)?;
    Ok(Image { width: w, height: h, rgb })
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

/// The models a request of `intent` may be sent to with `p`, in the order tried. Only OpenAI has more than one: a
/// typed "no such model" (not billed) moves on to the next. The user's own model (`<PREFIX>_GENFILL_OPENAI_MODEL`) is
/// the whole list.
pub fn models_for(p: Provider, intent: Intent) -> Vec<String> {
    let info = p.info();
    let first = match intent {
        Intent::Erase => info.remove_model,
        Intent::Edit => info.edit_model,
        Intent::Fill => info.fill_model,
    };
    if p != Provider::OpenAi {
        return vec![first.to_string()];
    }
    if let Some(own) = openai_model_override() {
        return vec![own];
    }
    let mut models = vec![first.to_string()];
    for m in OPENAI_MODELS {
        if !models.iter().any(|x| x == m) {
            models.push(m.to_string());
        }
    }
    models
}

/// What the caller decides about a generation's requests while they are made.
pub struct Posting<'a> {
    /// The models that may be asked ([`models_for`]); nothing else is.
    pub models: &'a [String],
    /// Asked before every request that carries the picture or is billed: `false` sends nothing more.
    pub may_post: &'a dyn Fn() -> bool,
    /// Whether the user asked to stop: work still queued at the service is asked to be dropped. What the service has
    /// accepted is still waited for.
    pub stopping: &'a dyn Fn() -> bool,
    /// Raised by the user's Cancel: a generation not yet fully sent is broken off. A reply is never cut off by it.
    pub abort_unsent: &'a AtomicBool,
}

/// What a generation came to: every picture that arrived, and why it stopped short, when it did.
#[derive(Debug, Default)]
pub struct Outcome {
    pub images: Vec<Image>,
    pub error: Option<GenError>,
}

impl Outcome {
    fn failed(e: GenError) -> Outcome {
        Outcome { error: Some(e), ..Outcome::default() }
    }
}

/// Run one generation (module docs); results come back in the provider's sizes. The one way out of this crate to a
/// service: the engine calls it only for a send the user approved.
pub fn post_generation(p: Provider, key: &str, at: &Endpoint, r: &Request, ctl: &Control, post: &Posting) -> Outcome {
    if p.is_local() {
        return match local(r, ctl) {
            Ok(images) => Outcome { images, ..Outcome::default() },
            Err(e) => Outcome::failed(e),
        };
    }
    let key = key.trim();
    if key.is_empty() {
        return Outcome::failed(GenError::NoKey);
    }
    if r.width == 0 || r.height == 0 || r.width.checked_mul(r.height) != Some(r.mask.len()) || r.mask.len().checked_mul(3) != Some(r.rgb.len()) {
        return Outcome::failed(GenError::Provider("the crop and its mask differ in size".into()));
    }
    let text = r.prompt.trim();
    match r.intent {
        Intent::Fill | Intent::Edit if text.is_empty() => {
            return Outcome::failed(GenError::Provider(
                "write what to do first: Generative Fill needs a prompt, and so does Remove with an instruction (leave Remove empty to erase)".into(),
            ));
        }
        Intent::Edit if p.info().edit_model.is_empty() => {
            return Outcome::failed(GenError::Provider(format!(
                "{} cannot follow a written instruction when removing: clear the text to erase the area, or choose OpenAI or Black Forest Labs",
                p.info().name
            )));
        }
        _ => {}
    }
    let n = variations_for(p, r.intent, r.variations);
    let started = Instant::now();
    let mut out = Vec::new();
    let done = match p {
        Provider::OpenAi => openai(key, at, r, n, ctl, post, &mut out),
        Provider::Bfl => (0..n).try_for_each(|i| bfl(key, at, r, i, ctl, started, post).map(|image| out.push(image))),
        Provider::Fal => fal(key, at, r, n, ctl, started, post, &mut out),
        Provider::Local => local(r, ctl).map(|images| out.extend(images)),
    };
    Outcome { images: out, error: done.err().map(|e| redacted(e, key)) }
}

/// `e` with the key taken out of what the service said.
fn redacted(e: GenError, key: &str) -> GenError {
    match e {
        GenError::Unauthorized(t) => GenError::Unauthorized(redact(&t, key)),
        GenError::NoAccess(t) => GenError::NoAccess(redact(&t, key)),
        GenError::NoModel(t) => GenError::NoModel(redact(&t, key)),
        GenError::Payment(t) => GenError::Payment(redact(&t, key)),
        GenError::RateLimited(t) => GenError::RateLimited(redact(&t, key)),
        GenError::Refused(t) => GenError::Refused(redact(&t, key)),
        GenError::Network(t) => GenError::Network(redact(&t, key)),
        GenError::Failed(t) => GenError::Failed(redact(&t, key)),
        GenError::Provider(t) => GenError::Provider(redact(&t, key)),
        e => e,
    }
}

/// A request the service accepted before, as it is on record.
#[derive(Clone, Copy, Debug)]
pub struct Accepted<'a> {
    /// Where its result will be ([`Journal::accepted`]).
    pub addresses: &'a Value,
    /// The pictures it asked for.
    pub asked: u32,
    /// How long ago it was sent.
    pub age: Duration,
}

/// Fetch the result of request `slot`. Reads only: nothing is sent, and nothing is billed.
pub fn fetch_result(p: Provider, key: &str, at: &Endpoint, slot: u32, on_record: &Accepted, ctl: &Control) -> Outcome {
    let Accepted { addresses, asked, age } = *on_record;
    let key = key.trim();
    if key.is_empty() {
        return Outcome::failed(GenError::NoKey);
    }
    let started = Instant::now();
    let text = |k: &str| addresses.get(k).and_then(Value::as_str);
    // these addresses were read from disk and are read with the key: fal's key goes to its queue alone
    let queue_only = |u: &str| at.mock || Url::parse(u).is_ok_and(|u| u.host == "queue.fal.run");
    if p == Provider::Fal && ![text("status"), text("response")].into_iter().flatten().all(queue_only) {
        return Outcome::failed(GenError::Provider("the result address on record is not the service's".into()));
    }
    let mut out = Vec::new();
    let done = match (p, text("polling"), text("status"), text("response")) {
        (Provider::Bfl, Some(polling), ..) => bfl_collect(key, at, slot, polling, age, ctl, started).map(|image| out.push(image)),
        (Provider::Fal, _, Some(status), Some(response)) => fal_collect(key, at, slot, (status, response), asked.clamp(1, 8), ctl, started, &mut out),
        _ => Err(GenError::Provider("there is nothing to fetch this result by".into())),
    };
    Outcome { images: out, error: done.err().map(|e| redacted(e, key)) }
}

/// The pictures a stored OpenAI reply holds ([`Journal::replied`]), in order; `None` for one without readable data.
/// For a reply that arrived and whose pictures were not all saved.
pub fn openai_pictures(reply: &[u8]) -> Vec<Option<Vec<u8>>> {
    let Ok(v) = json_body(reply) else { return Vec::new() };
    let Some(data) = v.get("data").and_then(Value::as_array) else { return Vec::new() };
    data.iter().take(8).map(|d| d.get("b64_json").and_then(Value::as_str).and_then(b64_decode)).collect()
}

/// [`post_generation`] with the default models and nothing held back, for the tests of the requests themselves.
#[cfg(test)]
pub(crate) fn generate(p: Provider, key: &str, at: &Endpoint, r: &Request, ctl: &Control) -> Result<Vec<Image>, GenError> {
    let models = models_for(p, r.intent);
    let may_post = || !ctl.cancel.load(Ordering::Relaxed);
    let post = Posting { models: &models, may_post: &may_post, stopping: &|| false, abort_unsent: ctl.cancel };
    let outcome = post_generation(p, key, at, r, ctl, &post);
    match outcome.error {
        Some(e) => Err(e),
        None => Ok(outcome.images),
    }
}

/// The models tried on OpenAI's edits endpoint, newest first (from OpenAI's image docs, 2026-12). `<PREFIX>_GENFILL_OPENAI_MODEL`
/// puts one of the user's own first. Only the typed `model_not_found` moves on to the next one.
pub const OPENAI_MODELS: [&str; 3] = [OPENAI_MODEL, "gpt-image-2.5-sunburst", "gpt-image-2"];

thread_local! {
    /// Per thread: a generation runs start to finish on one thread, so another area's (or test's) note is never taken by mistake.
    static MODEL_NOTE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// What to tell the user after a generation that fell back to another model (taken once, on the thread that made it).
pub fn take_model_note() -> Option<String> {
    MODEL_NOTE.with(|n| n.borrow_mut().take())
}

fn openai(key: &str, at: &Endpoint, r: &Request, n: u32, ctl: &Control, post: &Posting, out: &mut Vec<Image>) -> Result<(), GenError> {
    let mut skipped: Vec<String> = Vec::new();
    for (k, model) in post.models.iter().enumerate() {
        let had = out.len();
        match openai_with(model, key, at, r, n, ctl, post, out) {
            Ok(()) => {
                if !skipped.is_empty() {
                    let note = format!("OpenAI did not offer '{}' to your account, so '{model}' made this one.", skipped.join("', '"));
                    MODEL_NOTE.with(|n| *n.borrow_mut() = Some(note));
                }
                return Ok(());
            }
            // (only before anything came back: a picture already made is never asked for again of another model)
            Err(GenError::NoModel(_)) if k + 1 < post.models.len() && out.len() == had => skipped.push(model.clone()),
            Err(e) => return Err(e),
        }
    }
    Err(GenError::Provider("no OpenAI image model could be used".into()))
}

#[allow(clippy::too_many_arguments)]
fn openai_with(
    model: &str,
    key: &str,
    at: &Endpoint,
    r: &Request,
    n: u32,
    ctl: &Control,
    post: &Posting,
    out: &mut Vec<Image>,
) -> Result<(), GenError> {
    let (image, mask) = pngs(Provider::OpenAi, r)?;
    let prompt = match r.intent {
        Intent::Erase => REMOVE_PROMPT.to_string(),
        Intent::Edit => edit_prompt(r.prompt.trim()),
        Intent::Fill => fill_prompt(r.prompt.trim()),
    };
    // one request returns up to per_request images; a short reply is never asked for again (it would be billed again)
    let mut left = n;
    let mut slot = 0u32;
    while left > 0 {
        let ask = left.min(OPENAI.per_request);
        left -= ask;
        let mut m = Multipart::new(r.seed);
        // no `input_fidelity`: the API refuses to change it for these models (all inputs are high fidelity)
        m.text("model", model)
            .text("prompt", &prompt)
            .text("n", &ask.to_string())
            .text("size", openai_size(r.width, r.height))
            .text("quality", OPENAI_QUALITY)
            .text("output_format", "png")
            .file("image", "image.png", "image/png", &image)
            .file("mask", "mask.png", "image/png", &mask);
        let (ct, body) = m.finish();
        let headers = [("Authorization", format!("Bearer {key}")), ("Content-Type", ct)];
        let reply = post_once(Provider::OpenAi, slot, model, key, &at.url("/v1/images/edits")?, &headers, &body, ctl, post)?;
        ctl.journal(|j| j.replied(slot, &reply));
        let v = json_body(&reply)?;
        let data = v.get("data").and_then(Value::as_array).ok_or_else(|| GenError::Provider("no images in the reply".into()))?;
        if data.is_empty() {
            return Err(GenError::Provider("no images in the reply".into()));
        }
        // never more decoded than asked for; one that can't be read takes none of the others (all are paid for)
        let mut unreadable = None;
        let mut came = false;
        for (k, d) in data.iter().take(ask as usize).enumerate() {
            let bytes = d
                .get("b64_json")
                .and_then(Value::as_str)
                .ok_or_else(|| GenError::Provider("an image without data".into()))
                .and_then(|b| b64_decode(b).ok_or_else(|| GenError::Provider("unreadable image data".into())));
            match bytes.and_then(|bytes| {
                came = true;
                ctl.journal(|j| j.picture(slot, k as u32, &bytes));
                decode_picture(&bytes)
            }) {
                Ok(image) => out.push(image),
                Err(e) => {
                    unreadable.get_or_insert(e);
                }
            }
        }
        // (a reply none of whose pictures could be taken from it holds nothing to be had, and was paid for)
        match &unreadable {
            Some(e) if !came => ctl.journal(|j| j.failed(slot, e, Billed::Yes)),
            _ => ctl.journal(|j| j.received(slot)),
        }
        slot += 1;
        if let Some(e) = unreadable {
            return Err(e);
        }
    }
    Ok(())
}

/// A read of an accepted job answered with `status` and `e`: told to the journal when the job is over (asking again
/// would only be told the same).
fn job_read_failed(slot: u32, status: u16, e: &GenError, key: &str, ctl: &Control) {
    if status == 410 {
        ctl.journal(|j| j.gone(slot));
    } else if matches!(e, GenError::Refused(_)) || status == 422 {
        ctl.journal(|j| j.failed(slot, &redacted(e.clone(), key), Billed::Unknown));
    }
}

/// Poll `url` (with `headers`) until `done` says the reply holds the result, at most until the deadline. Returns the
/// reply and its body.
#[allow(clippy::too_many_arguments)]
fn poll(
    p: Provider,
    slot: u32,
    key: &str,
    url: &Url,
    headers: &[(&str, String)],
    ctl: &Control,
    started: Instant,
    done: impl Fn(&Value) -> Result<bool, GenError>,
) -> Result<(Value, Vec<u8>), GenError> {
    let mut wait = Duration::from_millis(500);
    loop {
        if ctl.cancel.load(Ordering::Relaxed) {
            return Err(GenError::Cancelled);
        }
        if started.elapsed() > ctl.deadline {
            return Err(GenError::Network("the provider took too long".into()));
        }
        let (status, reply) = call("GET", url, headers, None, ctl)?;
        if let Err(e) = check_status(p, status, &reply) {
            job_read_failed(slot, status, &e, key, ctl);
            return Err(e);
        }
        let v = json_body(&reply)?;
        if done(&v)? {
            return Ok((v, reply));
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

/// A result picture's bytes: a download (no key: pre-signed links), or a data URI.
fn fetch_bytes(p: Provider, at: &Endpoint, url: &str, ctl: &Control) -> Result<Vec<u8>, GenError> {
    if let Some(bytes) = data_uri_bytes(url) {
        return Ok(bytes);
    }
    let u = at.follow(p, url)?;
    let (status, bytes) = call("GET", &u, &[], None, ctl)?;
    check_download(status, &bytes)?;
    Ok(bytes)
}

fn bfl(key: &str, at: &Endpoint, r: &Request, i: u32, ctl: &Control, started: Instant, post: &Posting) -> Result<Image, GenError> {
    let (image, mask) = pngs(Provider::Bfl, r)?;
    let seed = r.seed.wrapping_add(u64::from(i)) % 4_294_967_294;
    let (model, body) = match r.intent {
        Intent::Erase => (
            "flux-tools/erase-v1",
            json!({"image": b64_encode(&image), "mask": b64_encode(&mask), "dilate_pixels": 4, "seed": seed, "output_format": "png", "safety_tolerance": 2}),
        ),
        // FLUX.2 [pro] has no mask field: crop with the selection painted green plus an instruction
        Intent::Edit | Intent::Fill => {
            let marked = png_encode(r.width, r.height, 3, &mark_selection(&r.rgb, &r.mask))
                .map_err(|e| GenError::Provider(format!("could not encode the crop: {e}")))?;
            let model = if r.intent == Intent::Fill { BFL.fill_model } else { BFL.edit_model };
            (
                model,
                json!({"prompt": marked_prompt(r.intent, r.prompt.trim()), "input_image": b64_encode(&marked), "width": r.width, "height": r.height, "seed": seed, "output_format": "png", "safety_tolerance": 2}),
            )
        }
    };
    let headers = [("x-key", key.to_string()), ("Content-Type", "application/json".to_string()), ("Accept", "application/json".to_string())];
    let body = serde_json::to_vec(&body).map_err(|e| GenError::Provider(e.to_string()))?;
    let reply = post_once(Provider::Bfl, i, model, key, &at.url(&format!("/v1/{model}"))?, &headers, &body, ctl, post)?;
    let v = json_body(&reply)?;
    let polling = v.get("polling_url").and_then(Value::as_str).ok_or_else(|| GenError::Provider("no polling address in the reply".into()))?;
    ctl.journal(|j| j.accepted(i, &json!({"polling": polling})));
    bfl_collect(key, at, i, polling, Duration::ZERO, ctl, started)
}

/// How long after a task was sent BFL may still answer "Task not found" for one it is only starting on. Later, such
/// replies end the wait (its results last 10 minutes; how long it keeps the task itself it does not say).
const BFL_NOT_FOUND_GRACE: Duration = Duration::from_secs(30);
/// The "Task not found" replies in a row, past that, that end the wait: one alone may come from a server that has not
/// heard of the task.
const BFL_NOT_FOUND_REPLIES: u32 = 3;
/// How long after it was sent a task that is not found is given up for good. Until then its record stays, to be fetched
/// again: a result given up while the service has it is paid for and lost, and asking again costs nothing.
const BFL_FORGOTTEN_AFTER: Duration = Duration::from_secs(60 * 60);

/// What a "Task not found" reply comes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotFound {
    /// Poll again.
    Wait,
    /// Stop waiting; the record stays to be fetched.
    StopWaiting,
    /// The record has nothing left to fetch.
    Gone,
}

/// `age`: how long ago the task was sent. `in_a_row`: the such replies in a row past the grace, this one included.
fn bfl_not_found(age: Duration, in_a_row: u32) -> NotFound {
    if age < BFL_NOT_FOUND_GRACE || in_a_row < BFL_NOT_FOUND_REPLIES {
        NotFound::Wait
    } else if age < BFL_FORGOTTEN_AFTER {
        NotFound::StopWaiting
    } else {
        NotFound::Gone
    }
}

/// Wait for and download what BFL accepted at `polling`, `age` ago.
fn bfl_collect(key: &str, at: &Endpoint, i: u32, polling: &str, age: Duration, ctl: &Control, started: Instant) -> Result<Image, GenError> {
    let called = Instant::now();
    let polling = at.follow(Provider::Bfl, polling)?;
    let headers = [("x-key", key.to_string())];
    let over = |e: GenError| {
        ctl.journal(|j| j.failed(i, &redacted(e.clone(), key), Billed::No));
        e
    };
    // "Task not found" replies in a row, past the grace
    let not_found = std::cell::Cell::new(0u32);
    let (res, reply) = poll(Provider::Bfl, i, key, &polling, &headers, ctl, started, |v| {
        let status = v.get("status").and_then(Value::as_str).unwrap_or_default();
        if status == "Task not found" {
            let age = age.saturating_add(called.elapsed());
            if age >= BFL_NOT_FOUND_GRACE {
                not_found.set(not_found.get().saturating_add(1));
            }
            // (neither error is `Failed`: that lets a send go on to its next area, and a service losing requests would
            // lose those too)
            return match bfl_not_found(age, not_found.get()) {
                NotFound::Wait => Ok(false),
                NotFound::StopWaiting => Err(GenError::Provider(
                    "the service says it does not have this request; it stays on record to be fetched, and may have been billed".into(),
                )),
                NotFound::Gone => {
                    ctl.journal(|j| j.gone(i));
                    Err(GenError::Provider("the service no longer has this request (it may have expired); it may still have been billed".into()))
                }
            };
        }
        not_found.set(0);
        match status {
            "Ready" => Ok(true),
            "Pending" | "Reasoning" | "Generating" | "Queued" => Ok(false),
            s if s.contains("Moderated") => Err(over(GenError::Refused(s.to_string()))),
            s @ ("Error" | "Failed") => Err(over(GenError::Failed(format!("status {s}")))),
            s => Err(GenError::Provider(format!("status {s}"))),
        }
    })?;
    ctl.journal(|j| j.replied(i, &reply));
    let sample = res.pointer("/result/sample").and_then(Value::as_str).ok_or_else(|| GenError::Provider("no result image".into()))?;
    let bytes = fetch_bytes(Provider::Bfl, at, sample, ctl)?;
    ctl.journal(|j| j.picture(i, 0, &bytes));
    // (what cannot be read is not what was paid for: it stays to be fetched again)
    let image = decode_picture(&bytes)?;
    ctl.journal(|j| j.received(i));
    Ok(image)
}

/// How long fal is asked to keep what it hosts for a request.
const FAL_KEEP_SECONDS: u32 = 24 * 60 * 60;

#[allow(clippy::too_many_arguments)]
fn fal(key: &str, at: &Endpoint, r: &Request, n: u32, ctl: &Control, started: Instant, post: &Posting, out: &mut Vec<Image>) -> Result<(), GenError> {
    let (image, mask) = pngs(Provider::Fal, r)?;
    let erase = r.intent == Intent::Erase;
    let (img_uri, mask_uri) = (format!("data:image/png;base64,{}", b64_encode(&image)), format!("data:image/png;base64,{}", b64_encode(&mask)));
    let headers = [
        ("Authorization", format!("Key {key}")),
        ("Content-Type", "application/json".to_string()),
        ("Accept", "application/json".to_string()),
        ("X-Fal-Store-IO", "0".to_string()),
        // what fal hosts for a request goes after a day (its default is the account's setting, "forever" if unset)
        ("X-Fal-Object-Lifecycle-Preference", json!({"expiration_duration_seconds": FAL_KEEP_SECONDS}).to_string()),
        // the person chose this model: fal is not to hand the picture to another one
        ("x-app-fal-disable-fallback", "true".to_string()),
    ];
    let one = |slot: u32, model: &str, body: Value, asked: u32, out: &mut Vec<Image>| -> Result<(), GenError> {
        let body = serde_json::to_vec(&body).map_err(|e| GenError::Provider(e.to_string()))?;
        let reply = post_once(Provider::Fal, slot, model, key, &at.url(&format!("/{model}"))?, &headers, &body, ctl, post)?;
        let v = json_body(&reply)?;
        let status_url = v.get("status_url").and_then(Value::as_str).ok_or_else(|| GenError::Provider("no status address in the reply".into()))?;
        let response_url =
            v.get("response_url").and_then(Value::as_str).ok_or_else(|| GenError::Provider("no result address in the reply".into()))?;
        ctl.journal(|j| j.accepted(slot, &json!({"status": status_url, "response": response_url})));
        // stopped while this was on its way: ask the service to drop it, if it has not started it
        // (the status read below says what happened; one already running finishes and is fetched)
        if (post.stopping)()
            && let Some(cancel_url) = v.get("cancel_url").and_then(Value::as_str)
        {
            match at.follow(Provider::Fal, cancel_url).and_then(|u| call("PUT", &u, &headers[..1], None, ctl)) {
                Ok((status, _)) if (200..300).contains(&status) => {}
                Ok((status, _)) => log::info!("generative fill: the queued request was not cancelled ({status})"),
                Err(e) => log::info!("generative fill: the queued request was not cancelled ({e})"),
            }
        }
        fal_collect(key, at, slot, (status_url, response_url), asked, ctl, started, out)
    };
    if erase {
        for slot in 0..n {
            let body = json!({"image_url": img_uri, "mask_url": mask_uri, "model": "best_quality", "mask_expansion": 4});
            one(slot, FAL.remove_model, body, 1, out)?;
        }
        Ok(())
    } else {
        one(
            0,
            FAL.fill_model,
            json!({"prompt": r.prompt.trim(), "image_url": img_uri, "mask_url": mask_uri, "num_images": n.min(FAL.per_request), "output_format": "png", "safety_tolerance": "2", "sync_mode": true, "seed": r.seed % 4_294_967_294}),
            n.min(FAL.per_request),
            out,
        )
    }
}

/// Wait for and download what fal accepted: `(status address, result address)`, `asked` pictures.
#[allow(clippy::too_many_arguments)]
fn fal_collect(
    key: &str,
    at: &Endpoint,
    slot: u32,
    (status_url, response_url): (&str, &str),
    asked: u32,
    ctl: &Control,
    started: Instant,
    out: &mut Vec<Image>,
) -> Result<(), GenError> {
    let headers = [("Authorization", format!("Key {key}"))];
    let (su, ru) = (at.follow(Provider::Fal, status_url)?, at.follow(Provider::Fal, response_url)?);
    let over = |e: GenError, billed: Billed| {
        ctl.journal(|j| j.failed(slot, &redacted(e.clone(), key), billed));
        e
    };
    poll(Provider::Fal, slot, key, &su, &headers, ctl, started, |v| match v.get("status").and_then(Value::as_str).unwrap_or_default() {
        // (a failed request is completed too, and says so)
        "COMPLETED" if v.get("error").is_some_and(|e| !e.is_null()) => {
            Err(over(GenError::Failed(error_text(v.to_string().as_bytes())), Billed::Unknown))
        }
        "COMPLETED" => Ok(true),
        "IN_QUEUE" | "IN_PROGRESS" => Ok(false),
        s => Err(GenError::Provider(format!("status {s}"))),
    })?;
    let (status, reply) = call("GET", &ru, &headers, None, ctl)?;
    if let Err(e) = check_status(Provider::Fal, status, &reply) {
        job_read_failed(slot, status, &e, key, ctl);
        return Err(e);
    }
    ctl.journal(|j| j.replied(slot, &reply));
    let v = json_body(&reply)?;
    // each picture stands for itself: one filtered or unreadable one takes none of the others with it
    let asked = asked as usize;
    let flags: Vec<bool> = v
        .get("has_nsfw_concepts")
        .and_then(Value::as_array)
        .map(|a| a.iter().take(asked).map(|b| b.as_bool() == Some(true)).collect())
        .unwrap_or_default();
    let imgs: Vec<Option<&str>> = match v.get("images").and_then(Value::as_array) {
        Some(a) => a.iter().take(asked).map(|i| i.get("url").and_then(Value::as_str)).collect(),
        None => v.pointer("/image/url").and_then(Value::as_str).map(Some).into_iter().collect(),
    };
    let filtered = flags.iter().filter(|f| **f).count();
    let (mut unfetched, mut unreadable, mut nameless, mut came) = (None, None, false, 0usize);
    for (k, url) in imgs.iter().enumerate() {
        if flags.get(k) == Some(&true) {
            continue;
        }
        let Some(url) = url else {
            nameless = true;
            continue;
        };
        match fetch_bytes(Provider::Fal, at, url, ctl) {
            Ok(bytes) => {
                ctl.journal(|j| j.picture(slot, k as u32, &bytes));
                came += 1;
                match decode_picture(&bytes) {
                    Ok(image) => out.push(image),
                    Err(e) => {
                        unreadable.get_or_insert(e);
                    }
                }
            }
            Err(e) => {
                unfetched.get_or_insert(e);
            }
        }
    }
    // (a picture that did not download, or cannot be read, is still there to be fetched)
    if let Some(e) = unfetched.or(unreadable) {
        return Err(e);
    }
    if came == 0 {
        // nothing came and nothing will: the job is over
        let e = if filtered > 0 {
            GenError::Refused(format!("{filtered} of {} pictures filtered", imgs.len().max(filtered)))
        } else {
            GenError::Provider("no images in the reply".into())
        };
        return Err(over(e, Billed::Yes));
    }
    ctl.journal(|j| j.received(slot));
    if filtered > 0 {
        return Err(GenError::Refused(format!("{filtered} of {} pictures filtered", imgs.len().max(filtered))));
    }
    if nameless {
        return Err(GenError::Provider("no images in the reply".into()));
    }
    Ok(())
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
    let n = variations_for(p, if remove { Intent::Erase } else { Intent::Fill }, variations);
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
