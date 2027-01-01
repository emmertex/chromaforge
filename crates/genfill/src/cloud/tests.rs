//! Every provider client against the local mock server (never the internet).

use super::mock::{MockServer, mean_filler};
use super::*;
use std::sync::Mutex;

const KEY: &str = "test-key-not-real-0001";

fn request(w: usize, h: usize, prompt: &str, n: u32) -> Request {
    request_as(w, h, prompt, n, Intent::of(false, prompt))
}

fn request_as(w: usize, h: usize, prompt: &str, n: u32, intent: Intent) -> Request {
    let rgb: Vec<u8> = (0..w * h).flat_map(|i| [(i % w * 255 / w) as u8, 120, 60]).collect();
    let mask: Vec<u8> = (0..w * h).map(|i| if (i % w).abs_diff(w / 2) < w / 8 && (i / w).abs_diff(h / 2) < h / 8 { 255 } else { 0 }).collect();
    Request { width: w, height: h, rgb, mask, prompt: prompt.into(), intent, variations: n, seed: 3 }
}

fn ctl(cancel: &AtomicBool) -> Control<'_> {
    Control { cancel, stall: Duration::from_secs(10), deadline: Duration::from_secs(30), journal: None }
}

#[test]
fn every_provider_round_trips_through_the_mock() {
    let mock = MockServer::start(0, Some(KEY), mean_filler()).unwrap();
    let at = Endpoint::mock(&mock.base).unwrap();
    let cancel = AtomicBool::new(false);
    for p in SERVICES {
        for (prompt, intent) in [("", Intent::Erase), ("green lawn", Intent::Fill)] {
            let r = request_as(96, 64, prompt, 2, intent);
            let out = generate(p, KEY, &at, &r, &ctl(&cancel)).unwrap_or_else(|e| panic!("{p:?} {prompt:?}: {e}"));
            assert_eq!(out.len(), 2, "{p:?}");
            for img in &out {
                assert_eq!(img.rgb.len(), img.width * img.height * 3);
                if p == Provider::OpenAi {
                    assert_eq!((img.width, img.height), (1536, 1024), "OpenAI answers in the requested size");
                } else {
                    assert_eq!((img.width, img.height), (96, 64));
                    // hole filled (mean of kept pixels), rest kept
                    let c = (32 * 96 + 48) * 3;
                    assert_ne!(img.rgb[c..c + 3], r.rgb[c..c + 3]);
                    assert_eq!(img.rgb[..3], r.rgb[..3]);
                }
            }
        }
    }
    let seen = mock.seen();
    assert!(seen.iter().all(|s| s.authorized || s.path.starts_with("/mock/sample/")));
    let openai = seen.iter().find(|s| s.path == "/v1/images/edits").unwrap();
    for f in ["model", "prompt", "n", "size", "quality", "output_format", "image", "mask"] {
        assert!(openai.fields.iter().any(|x| x == f), "OpenAI field {f}: {:?}", openai.fields);
    }
    assert!(seen.iter().any(|s| s.path == "/v1/flux-tools/erase-v1"));
    // Generative Fill: FLUX.2 [pro] (no mask; selection painted into the picture), never FLUX.1 Fill
    assert!(seen.iter().any(|s| s.path == "/v1/flux-2-pro" && s.fields.iter().any(|f| f == "input_image") && !s.fields.iter().any(|f| f == "mask")));
    assert!(seen.iter().all(|s| s.path != "/v1/flux-pro-1.0-fill"));
    assert!(seen.iter().any(|s| s.path == "/fal-ai/object-removal/mask"));
    // fal is asked not to store the request
    assert!(seen.iter().filter(|s| s.method == "POST" && s.path.starts_with("/fal-ai/")).all(|s| s.store_io.as_deref() == Some("0")));
}

#[test]
fn a_wrong_key_is_refused_and_never_echoed() {
    let mock = MockServer::start(0, Some(KEY), mean_filler()).unwrap();
    let at = Endpoint::mock(&mock.base).unwrap();
    let cancel = AtomicBool::new(false);
    let wrong = "wrong-key-abcdefghijkl";
    for p in SERVICES {
        let e = generate(p, wrong, &at, &request(64, 64, "", 1), &ctl(&cancel)).unwrap_err();
        assert!(matches!(e, GenError::Unauthorized(_)), "{p:?}: {e}");
        assert!(!e.to_string().contains(wrong));
    }
    assert_eq!(generate(Provider::OpenAi, " ", &at, &request(64, 64, "", 1), &ctl(&cancel)), Err(GenError::NoKey));
}

#[test]
fn cancel_and_bad_input_end_cleanly() {
    let mock = MockServer::start(0, Some(KEY), mean_filler()).unwrap();
    let at = Endpoint::mock(&mock.base).unwrap();
    let cancel = AtomicBool::new(true);
    assert_eq!(generate(Provider::Bfl, KEY, &at, &request(64, 64, "x", 1), &ctl(&cancel)), Err(GenError::Cancelled));
    let cancel = AtomicBool::new(false);
    let mut r = request(64, 64, "x", 1);
    r.mask.pop();
    assert!(matches!(generate(Provider::Fal, KEY, &at, &r, &ctl(&cancel)), Err(GenError::Provider(_))));
    // nothing listens here
    let dead = Endpoint::mock("http://127.0.0.1:9").unwrap();
    assert!(matches!(generate(Provider::OpenAi, KEY, &dead, &request(64, 64, "", 1), &ctl(&cancel)), Err(GenError::Network(_))));
}

#[test]
fn the_mock_endpoint_must_be_local_and_follow_ups_must_stay_with_the_provider() {
    assert!(Endpoint::mock("http://example.com:8080").is_err());
    assert!(Endpoint::mock("http://127.0.0.1:18510").is_ok());
    let real = Endpoint::real(Provider::Bfl);
    assert!(real.follow(Provider::Bfl, "https://api.eu.bfl.ai/v1/get_result?id=1").is_ok());
    assert!(real.follow(Provider::Bfl, "https://evil.example/steal").is_err());
    assert!(real.follow(Provider::Bfl, "http://api.bfl.ai/v1/get_result").is_err(), "plain http is not followed");
    assert!(real.follow(Provider::Fal, "https://v3.fal.media/files/x.png").is_ok());
    assert!(Endpoint::real(Provider::Fal).follow(Provider::Fal, "https://notfal.run.example/x").is_err());
}

/// Prices from each service's formula, at and one past each megapixel step.
#[test]
fn prices_follow_the_services_formulas() {
    use Provider::{Bfl, Fal, Local, OpenAi};
    let at = |p, intent, size, images| price_for(false, p, intent, size, size, images).unwrap();
    let is = |got: Price, usd: f64, upper_bound: bool| {
        assert!((got.usd - usd).abs() < 1e-9 && got.upper_bound == upper_bound, "{got:?}, want {usd} {upper_bound}");
    };
    let mib = 1_048_576;
    // BFL: megapixels of 2^20 px, rounded up, input and output each
    is(at(Bfl, Intent::Fill, (1024, 1024), 1), 0.045, false);
    is(at(Bfl, Intent::Fill, (mib, 1), 1), 0.045, false);
    is(at(Bfl, Intent::Fill, (mib + 1, 1), 1), 0.075, false);
    is(at(Bfl, Intent::Edit, (1536, 1024), 1), 0.075, false);
    is(at(Bfl, Intent::Fill, (2048, 2048), 1), 0.135, false);
    is(at(Bfl, Intent::Fill, (2048, 2048), 4), 0.54, false);
    is(at(Bfl, Intent::Erase, (1024, 1024), 1), 0.034, true);
    is(at(Bfl, Intent::Erase, (2048, 2048), 1), 0.058, true);
    // fal fill: megapixels of 10^6 px, rounded up per image
    is(at(Fal, Intent::Fill, (1000, 1000), 1), 0.05, true);
    is(at(Fal, Intent::Fill, (1_000_001, 1), 1), 0.10, true);
    is(at(Fal, Intent::Fill, (2048, 2048), 2), 0.50, true);
    // fal erase: per request, whatever the size
    is(at(Fal, Intent::Erase, (2048, 2048), 3), 0.072, false);
    // OpenAI: input tokens per request of up to four, output tokens per image, more for a square one
    is(at(OpenAi, Intent::Fill, (1536, 1024), 1), 0.054088, false);
    is(at(OpenAi, Intent::Fill, (1024, 1536), 1), 0.054088, false);
    is(at(OpenAi, Intent::Fill, (1024, 1024), 1), 0.065608, false);
    is(at(OpenAi, Intent::Fill, (1536, 1024), 4), 0.012928 + 4.0 * 0.04116, false);
    is(at(OpenAi, Intent::Fill, (1536, 1024), 5), 2.0 * 0.012928 + 5.0 * 0.04116, false);
    is(at(Local, Intent::Fill, (1024, 1024), 4), 0.0, false);
    // a model of the user's own has no known price; the others are not OpenAI's
    assert_eq!(price_for(true, OpenAi, Intent::Fill, (8, 8), (8, 8), 1), None);
    assert!(price_for(true, Bfl, Intent::Fill, (8, 8), (8, 8), 1).is_some());
    // nothing is free for being small or empty, and nothing overflows for being huge
    is(at(Bfl, Intent::Fill, (0, 0), 1), 0.045, false);
    assert!(at(Fal, Intent::Fill, (usize::MAX, usize::MAX), 1).usd.is_finite());
    assert_eq!(PRICES_CHECKED.len(), 10);
}

/// The mock setting: unset or blank is the service; anything else must be a loopback address or nothing is sent.
#[test]
fn an_unusable_mock_setting_is_an_error_never_the_paid_service() {
    let resolve = |v: Option<&str>| Endpoint::from_setting(Provider::OpenAi, "X_GENFILL_MOCK", v.map(std::ffi::OsStr::new));
    for unset in [None, Some(""), Some("  ")] {
        assert_eq!(resolve(unset), Ok(Endpoint::real(Provider::OpenAi)), "{unset:?}");
    }
    for mock in ["http://127.0.0.1:18510", " http://localhost:18510/ ", "http://[::1]:18510"] {
        assert!(resolve(Some(mock)).is_ok_and(|e| e.is_mock()), "{mock}");
    }
    for bad in [
        "127.0.0.1:18510",
        "18510",
        "yes",
        "http://example.com",
        "http://localhost.example.com",
        "http://127.example.com",
        "http://127.0.0.1.example.com",
        "http://127.0.0.2",
        "http://127.0.0.1@example.com",
    ] {
        let e = resolve(Some(bad)).expect_err(bad);
        assert!(e.contains("GENFILL_MOCK"), "{bad}: {e}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        assert!(Endpoint::from_setting(Provider::Bfl, "X_GENFILL_MOCK", Some(std::ffi::OsStr::from_bytes(b"\xff"))).is_err());
    }
}

#[test]
fn provider_facts_are_complete() {
    for p in SERVICES {
        let i = p.info();
        assert_eq!(Provider::from_id(i.id), Some(p));
        assert!(i.max_side >= 1024 && i.policy.url.starts_with("https://") && i.key_url.starts_with("https://"));
        assert!(!i.policy.summary.is_empty());
    }
    // this computer: listed first, free, no key page, its policy page the model's
    let l = Provider::Local.info();
    assert_eq!(ALL[0], Provider::Local);
    assert_eq!(Provider::from_id("local"), Some(Provider::Local));
    assert!(Provider::Local.is_local() && !SERVICES.iter().any(|p| p.is_local()));
    assert!(l.key_url.is_empty() && l.policy.url.starts_with("https://") && !l.policy.trains_by_default);
    assert_eq!(requests_for(Provider::OpenAi, 3, true), 1);
    assert_eq!(requests_for(Provider::Bfl, 3, true), 3);
    assert_eq!(openai_size(300, 100), "1536x1024");
    assert_eq!(openai_size(100, 300), "1024x1536");
    assert_eq!(openai_size(100, 100), "1024x1024");
}

fn posts(mock: &MockServer) -> usize {
    mock.seen().iter().filter(|s| s.method == "POST").count()
}

/// A connection breaking while fetching the result is retried on a new one: the generation still
/// arrives, paid once.
#[test]
fn a_broken_connection_while_polling_is_tried_again() {
    let mock = MockServer::start(0, Some(KEY), mean_filler()).unwrap();
    let at = Endpoint::mock(&mock.base).unwrap();
    let cancel = AtomicBool::new(false);
    mock.drop_next("/v1/get_result", 2);
    let out = generate(Provider::Bfl, KEY, &at, &request(64, 64, "", 1), &ctl(&cancel)).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(posts(&mock), 1, "one paid request");
    assert!(mock.seen().iter().filter(|s| s.path == "/v1/get_result").count() >= 3);
}

/// What a journal was told, in order.
#[derive(Default)]
struct Told {
    lines: Mutex<Vec<String>>,
    addresses: Mutex<Vec<(u32, Value)>>,
    /// Refuse to record a request.
    full: bool,
}

impl Told {
    fn say(&self, line: String) {
        self.lines.lock().unwrap().push(line);
    }
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.lines.lock().unwrap())
    }
}

impl Journal for Told {
    fn sending(&self, slot: u32, model: &str) -> Result<(), String> {
        if self.full {
            return Err("the disk is full".into());
        }
        self.say(format!("{slot} sending {model}"));
        Ok(())
    }
    fn accepted(&self, slot: u32, addresses: &Value) {
        self.addresses.lock().unwrap().push((slot, addresses.clone()));
        self.say(format!("{slot} accepted"));
    }
    fn replied(&self, slot: u32, reply: &[u8]) {
        assert!(!reply.is_empty());
        self.say(format!("{slot} replied"));
    }
    fn picture(&self, slot: u32, k: u32, bytes: &[u8]) {
        assert!(!bytes.is_empty());
        self.say(format!("{slot} picture {k}"));
    }
    fn received(&self, slot: u32) {
        self.say(format!("{slot} received"));
    }
    fn failed(&self, slot: u32, error: &GenError, billed: Billed) {
        assert!(!error.to_string().contains(KEY));
        self.say(format!("{slot} failed {billed:?}"));
    }
    fn gone(&self, slot: u32) {
        self.say(format!("{slot} gone"));
    }
}

/// A result that could not be fetched is fetched by its address, without sending (or paying for) anything again.
#[test]
fn a_paid_generation_is_fetched_again_not_bought_again() {
    let mock = MockServer::start(0, Some(KEY), mean_filler()).unwrap();
    let at = Endpoint::mock(&mock.base).unwrap();
    let cancel = AtomicBool::new(false);
    for (p, poll) in [(Provider::Bfl, "/v1/get_result"), (Provider::Fal, "/fal-ai/object-removal/mask/requests/")] {
        let before = posts(&mock);
        let told = Told::default();
        let c = Control { journal: Some(&told), ..ctl(&cancel) };
        mock.drop_next(poll, READ_TRIES as usize);
        let e = generate(p, KEY, &at, &request(64, 64, "", 1), &c).unwrap_err();
        assert!(matches!(&e, GenError::Network(m) if m.contains("tried 3 times")), "{p:?}: {e}");
        assert_eq!(posts(&mock) - before, 1, "{p:?}: paid once");
        let lines = told.take();
        assert!(lines.first().is_some_and(|l| l.starts_with("0 sending")), "{p:?}: {lines:?}");
        // not over: nothing says it failed
        assert_eq!(&lines[1..], ["0 accepted"], "{p:?}");
        let (slot, addresses) = told.addresses.lock().unwrap().pop().unwrap();
        let out = fetch_result(p, KEY, &at, slot, &addresses, 1, &c);
        assert_eq!((out.images.len(), &out.error), (1, &None), "{p:?}");
        assert_eq!(posts(&mock) - before, 1, "{p:?}: not paid for again");
        assert_eq!(told.take(), ["0 replied", "0 picture 0", "0 received"], "{p:?}");
    }
}

#[test]
fn a_request_is_written_down_before_it_is_posted_or_not_posted() {
    let mock = MockServer::start(0, Some(KEY), mean_filler()).unwrap();
    let at = Endpoint::mock(&mock.base).unwrap();
    let cancel = AtomicBool::new(false);
    for p in SERVICES {
        let full = Told { full: true, ..Told::default() };
        let c = Control { journal: Some(&full), ..ctl(&cancel) };
        let e = generate(p, KEY, &at, &request(64, 64, "", 1), &c).unwrap_err();
        assert!(e.to_string().contains("not sent: the disk is full"), "{p:?}: {e}");
    }
    assert_eq!(posts(&mock), 0);
    // OpenAI answers at once: reply, then its pictures, then received
    let told = Told::default();
    let c = Control { journal: Some(&told), ..ctl(&cancel) };
    generate(Provider::OpenAi, KEY, &at, &request(64, 64, "x", 2), &c).unwrap();
    let lines = told.take();
    assert!(lines.first().is_some_and(|l| l.starts_with("0 sending gpt-image")), "{lines:?}");
    assert_eq!(&lines[1..], ["0 replied", "0 picture 0", "0 picture 1", "0 received"]);
}

#[test]
fn what_is_billed_is_said_only_when_it_is_certain() {
    let billed = |p, status, body: &str| billed_of(p, status, body.as_bytes());
    for status in [401, 402, 403] {
        assert_eq!(billed(Provider::Bfl, status, "{}"), Billed::No, "{status}");
    }
    assert_eq!(billed(Provider::Bfl, 400, "{}"), Billed::Unknown);
    assert_eq!(billed(Provider::Bfl, 404, "{}"), Billed::Unknown);
    assert_eq!(billed(Provider::OpenAi, 400, r#"{"error":{"type":"invalid_request_error"}}"#), Billed::No);
    assert_eq!(billed(Provider::OpenAi, 400, r#"{"error":{"type":"invalid_request_error","code":"moderation_blocked"}}"#), Billed::Unknown);
    assert_eq!(billed(Provider::OpenAi, 400, "{}"), Billed::Unknown);
    assert_eq!(billed(Provider::OpenAi, 500, "{}"), Billed::Unknown);
    assert_eq!(billed(Provider::Fal, 500, "{}"), Billed::No);
    assert_eq!(billed(Provider::Fal, 599, "{}"), Billed::No);
    assert_eq!(billed(Provider::Fal, 422, "{}"), Billed::Unknown);
}

/// A paid request whose connection broke after delivery is not resent by itself (may have been
/// accepted and billed); the user decides via Retry.
#[test]
fn a_request_that_reached_the_provider_is_not_sent_twice() {
    let mock = MockServer::start(0, Some(KEY), mean_filler()).unwrap();
    let at = Endpoint::mock(&mock.base).unwrap();
    let cancel = AtomicBool::new(false);
    mock.drop_next("/v1/flux-tools/erase-v1", 1);
    let e = generate(Provider::Bfl, KEY, &at, &request(64, 64, "", 1), &ctl(&cancel)).unwrap_err();
    assert!(matches!(e, GenError::Network(_)), "{e}");
    assert_eq!(posts(&mock), 1);
}

#[test]
fn remove_with_text_is_an_instruction_edit_and_never_an_inpaint() {
    let mock = MockServer::start(0, Some(KEY), mean_filler()).unwrap();
    let at = Endpoint::mock(&mock.base).unwrap();
    let cancel = AtomicBool::new(false);
    let r = request_as(96, 64, "the red cup", 1, Intent::Edit);
    for p in [Provider::Bfl, Provider::OpenAi] {
        generate(p, KEY, &at, &r, &ctl(&cancel)).unwrap_or_else(|e| panic!("{p:?}: {e}"));
    }
    let seen = mock.seen();
    // BFL: FLUX.2 [pro] with selection painted green; FLUX.1 fill (painted a red blob) never used
    let bfl = seen.iter().find(|s| s.path == "/v1/flux-2-pro").unwrap();
    let said = bfl.prompt.as_deref().unwrap_or_default();
    assert!(said.contains("the red cup") && said.contains("green area only"), "{said}");
    assert!(seen.iter().all(|s| s.path != "/v1/flux-pro-1.0-fill" && s.path != "/v1/flux-tools/erase-v1"));
    // OpenAI: edit instruction with the mask, current model
    let oa = seen.iter().find(|s| s.path == "/v1/images/edits").unwrap();
    assert_eq!(oa.model.as_deref(), Some("gpt-image-2.6-sunburst"));
    assert!(oa.prompt.as_deref().unwrap_or_default().starts_with("Edit only the masked area"));
    // services without instruction edit refuse plainly, send nothing
    let before = mock.seen().len();
    let e = generate(Provider::Fal, KEY, &at, &r, &ctl(&cancel)).unwrap_err();
    assert!(matches!(&e, GenError::Provider(t) if t.contains("clear the text to erase")), "{e}");
    assert_eq!(mock.seen().len(), before);
}

#[test]
fn generative_fill_and_text_edits_need_text() {
    let mock = MockServer::start(0, Some(KEY), mean_filler()).unwrap();
    let at = Endpoint::mock(&mock.base).unwrap();
    let cancel = AtomicBool::new(false);
    for intent in [Intent::Fill, Intent::Edit] {
        let e = generate(Provider::Bfl, KEY, &at, &request_as(64, 64, "  ", 1, intent), &ctl(&cancel)).unwrap_err();
        assert!(matches!(&e, GenError::Provider(t) if t.contains("write what to do")), "{intent:?}: {e}");
    }
    assert!(mock.seen().is_empty());
}

#[test]
fn the_selection_is_painted_solid_green() {
    let rgb = vec![10u8; 4 * 3];
    let out = mark_selection(&rgb, &[0, 255, 127, 128]);
    assert_eq!(out, vec![10, 10, 10, 0, 255, 0, 10, 10, 10, 0, 255, 0]);
    assert_eq!(Intent::of(false, ""), Intent::Erase);
    assert_eq!(Intent::of(false, "x"), Intent::Edit);
    assert_eq!(Intent::of(true, ""), Intent::Fill);
}

#[test]
fn a_retired_name_says_so_and_an_unknown_one_does_not() {
    assert_eq!(Provider::from_id("stability"), None);
    assert!(Provider::parse("stability").is_err_and(|e| e.contains("retired")));
    // only the exact name it had is the retired one
    for other in ["Stability", "stability ", "nobody", ""] {
        assert!(Provider::parse(other).is_err_and(|e| e.contains("unknown provider") && !e.contains("retired")), "{other:?}");
    }
    for p in ALL {
        assert_eq!(Provider::parse(p.info().id), Ok(p));
    }
}
