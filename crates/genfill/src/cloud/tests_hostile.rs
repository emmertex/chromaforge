//! Provider clients against a scripted, misbehaving loopback HTTP server: error statuses, oversized
//! and truncated replies, non-PNG bodies. Every case must end in a readable [`GenError`], never a
//! panic, hang or huge allocation. Happy paths live in the friendly mock ([`super::mock`]); this
//! server only answers what each test scripts.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::util::{b64_encode, png_encode};
use super::*;

const KEY: &str = "test-key-not-real-0002";

/// What one connection gets back: raw bytes, or `head` then a streamed body of `n` zero bytes.
enum Answer {
    Raw(Vec<u8>),
    Stream { head: Vec<u8>, n: usize },
}

fn http(status: &str, ctype: &str, body: &[u8]) -> Answer {
    let mut v = format!("HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
    v.extend_from_slice(body);
    Answer::Raw(v)
}

/// Loopback server answering each request with `script(method, path, base)`; lives as long as the test.
fn serve(script: impl Fn(&str, &str, &str) -> Answer + Send + Sync + 'static) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    let script = Arc::new(script);
    let b = base.clone();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let (script, b) = (script.clone(), b.clone());
            std::thread::spawn(move || answer(s, &*script, &b));
        }
    });
    base
}

fn answer(mut s: TcpStream, script: &dyn Fn(&str, &str, &str) -> Answer, base: &str) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let len: usize =
        head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0))).unwrap_or(0);
    while buf.len() < head_end + len {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let mut first = head.split_whitespace();
    let (method, path) = (first.next().unwrap_or("").to_string(), first.next().unwrap_or("").to_string());
    match script(&method, &path, base) {
        Answer::Raw(b) => {
            let _ = s.write_all(&b);
        }
        Answer::Stream { head, n } => {
            if s.write_all(&head).is_err() {
                return;
            }
            let zeros = vec![0u8; 1 << 20];
            let mut left = n;
            while left > 0 {
                let k = left.min(zeros.len());
                if s.write_all(&zeros[..k]).is_err() {
                    break; // client stopped reading: expected
                }
                left -= k;
            }
        }
    }
    let _ = s.flush();
}

fn request() -> Request {
    let (w, h) = (32, 32);
    let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i % 251) as u8).collect();
    let mask: Vec<u8> = (0..w * h).map(|i| if i % w > w / 2 { 255 } else { 0 }).collect();
    Request { width: w, height: h, rgb, mask, prompt: String::new(), intent: Intent::Erase, variations: 1, seed: 1 }
}

fn run(p: Provider, base: &str) -> Result<Vec<Image>, GenError> {
    let cancel = AtomicBool::new(false);
    let ctl = Control { cancel: &cancel, stall: Duration::from_secs(10), deadline: Duration::from_secs(30), journal: None };
    generate(p, KEY, &Endpoint::mock(base).unwrap(), &request(), &ctl)
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for b in data {
        c ^= u32::from(*b);
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// PNG signature, valid IHDR claiming `w × h` RGB pixels, empty IDAT: header reads, pixels don't.
fn png_claiming(w: u32, h: u32) -> Vec<u8> {
    let mut chunk = b"IHDR".to_vec();
    chunk.extend_from_slice(&w.to_be_bytes());
    chunk.extend_from_slice(&h.to_be_bytes());
    chunk.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    v.extend_from_slice(&13u32.to_be_bytes());
    v.extend_from_slice(&chunk);
    v.extend_from_slice(&crc32(&chunk).to_be_bytes());
    v.extend_from_slice(&0u32.to_be_bytes());
    v.extend_from_slice(b"IDAT");
    v.extend_from_slice(&crc32(b"IDAT").to_be_bytes());
    v
}

/// OpenAI answers `/v1/images/edits` with JSON `{"data": [{"b64_json": <b64>}]}`; the reply under test goes there.
fn openai_image(bytes: Vec<u8>) -> Answer {
    http("200 OK", "application/json", json!({"data": [{"b64_json": b64_encode(&bytes)}]}).to_string().as_bytes())
}

/// Status and the service's typed code decide what a failure is; its words are only shown.
#[test]
fn error_replies_are_classified_by_status_and_typed_code() {
    use Provider::{Bfl, Fal, OpenAi};
    type Want = fn(&GenError) -> bool;
    let refused: Want = |e| matches!(e, GenError::Refused(_));
    let other: Want = |e| matches!(e, GenError::Provider(_));
    let payment: Want = |e| matches!(e, GenError::Payment(_));
    let rate: Want = |e| matches!(e, GenError::RateLimited(_));
    let no_access: Want = |e| matches!(e, GenError::NoAccess(_));
    let no_model: Want = |e| matches!(e, GenError::NoModel(_));
    let bad_key: Want = |e| matches!(e, GenError::Unauthorized(_));
    let cases: Vec<(Provider, &str, &str, Want)> = vec![
        (OpenAi, "401 Unauthorized", r#"{"error":{"message":"bad key","code":"invalid_api_key"}}"#, bad_key),
        (OpenAi, "403 Forbidden", "nope", no_access),
        (OpenAi, "402 Payment Required", r#"{"error":{"message":"out of credits"}}"#, payment),
        (OpenAi, "429 Too Many Requests", r#"{"error":{"message":"slow down","code":"rate_limit_exceeded"}}"#, rate),
        (OpenAi, "429 Too Many Requests", r#"{"error":{"message":"x","code":"insufficient_quota"}}"#, payment),
        (OpenAi, "429 Too Many Requests", r#"{"error":{"message":"x","code":"credit_balance_exhausted"}}"#, payment),
        (OpenAi, "429 Too Many Requests", r#"{"error":{"message":"x","type":"insufficient_quota"}}"#, payment),
        (OpenAi, "400 Bad Request", r#"{"error":{"message":"x","code":"moderation_blocked"}}"#, refused),
        (OpenAi, "404 Not Found", r#"{"error":{"message":"x","code":"model_not_found"}}"#, no_model),
        // words that used to decide, with no typed code, decide nothing
        (OpenAi, "400 Bad Request", r#"{"error":{"message":"blocked by the safety and moderation system (nsfw)"}}"#, other),
        (OpenAi, "400 Bad Request", r#"{"error":{"message":"The model 'x' does not exist."}}"#, other),
        (Bfl, "402 Payment Required", r#"{"detail":"no credits"}"#, payment),
        (Bfl, "403 Forbidden", r#"{"detail":"no"}"#, no_access),
        (Bfl, "429 Too Many Requests", r#"{"detail":"slow"}"#, rate),
        (Bfl, "422 Unprocessable", r#"{"detail":[{"msg":"safety_tolerance is out of range","type":"value_error"}]}"#, other),
        (Fal, "401 Unauthorized", r#"{"detail":"bad key"}"#, bad_key),
        (Fal, "403 Forbidden", r#"{"detail":"account locked"}"#, payment),
        (Fal, "422 Unprocessable", r#"{"detail":[{"msg":"flagged","type":"content_policy_violation"}]}"#, refused),
        (Fal, "422 Unprocessable", r#"[{"msg":"flagged","type":"content_policy_violation"}]"#, refused),
        (Fal, "422 Unprocessable", r#"{"detail":[{"msg":"moderation field required","type":"missing"}]}"#, other),
    ];
    for (p, status, body, want) in cases {
        let (st, b) = (status.to_string(), body.as_bytes().to_vec());
        let base = serve(move |_, _, _| http(&st, "application/json", &b));
        let e = run(p, &base).unwrap_err();
        assert!(want(&e), "{p:?} {status} {body}: {e:?}");
    }
    for (status, body) in [("500 Internal Server Error", "<html>oops</html>"), ("503 Service Unavailable", "")] {
        let base = serve(move |_, _, _| http(status, "application/json", body.as_bytes()));
        let e = run(OpenAi, &base).unwrap_err();
        assert!(matches!(&e, GenError::Failed(m) if m.starts_with(&status[..3])), "{e:?}");
    }
    // status line that is no status at all
    let base = serve(|_, _, _| http("abc nonsense", "application/json", b""));
    assert!(matches!(run(OpenAi, &base), Err(GenError::Network(_) | GenError::Provider(_))));
}

/// One paid request per batch: a short reply is not asked for again, and a surplus is not decoded.
#[test]
fn a_reply_with_the_wrong_number_of_images_is_taken_as_it_is() {
    let png = b64_encode(&png_encode(8, 8, 3, &[90; 8 * 8 * 3]).unwrap());
    let reply = |images: usize, junk: usize| {
        let mut data = vec![json!({"b64_json": png}); images];
        data.extend(vec![json!({"b64_json": "not an image"}); junk]);
        json!({ "data": data }).to_string()
    };
    for (asked, sent, junk, got, requests) in [(3, 1, 0, 1, 1), (4, 4, 0, 4, 1), (5, 4, 0, 5, 2), (2, 2, 3, 2, 1), (8, 1, 0, 2, 2)] {
        let posts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (count, first) = (posts.clone(), reply(sent, junk));
        let base = serve(move |_, _, _| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            http("200 OK", "application/json", first.as_bytes())
        });
        let cancel = AtomicBool::new(false);
        let ctl = Control { cancel: &cancel, stall: Duration::from_secs(10), deadline: Duration::from_secs(30), journal: None };
        let mut r = request();
        r.variations = asked;
        let out = generate(Provider::OpenAi, KEY, &Endpoint::mock(&base).unwrap(), &r, &ctl).unwrap();
        // 5 asked: 4 then 1 (never more taken than that batch asked for)
        assert_eq!(out.len(), got, "asked {asked}, sent {sent}+{junk}");
        assert_eq!(posts.load(std::sync::atomic::Ordering::SeqCst), requests, "asked {asked}");
    }
}

/// fal hands back addresses: no more of them are fetched than images were asked for.
#[test]
fn no_more_fal_results_are_fetched_than_were_asked_for() {
    let png = png_encode(8, 8, 3, &[90; 8 * 8 * 3]).unwrap();
    for (asked, listed, fetched) in [(1, 4, 1), (2, 3, 2), (3, 1, 1)] {
        let gets = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (count, png) = (gets.clone(), png.clone());
        let base = serve(move |method, path, base| {
            let ok = |v: serde_json::Value| http("200 OK", "application/json", v.to_string().as_bytes());
            match (method, path) {
                ("POST", _) => ok(json!({"status_url": format!("{base}/s"), "response_url": format!("{base}/r")})),
                (_, "/s") => ok(json!({"status": "COMPLETED"})),
                (_, "/r") => ok(json!({"images": (0..listed).map(|i| json!({"url": format!("{base}/img{i}")})).collect::<Vec<_>>()})),
                _ => {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    http("200 OK", "image/png", &png)
                }
            }
        });
        let cancel = AtomicBool::new(false);
        let ctl = Control { cancel: &cancel, stall: Duration::from_secs(10), deadline: Duration::from_secs(30), journal: None };
        let mut r = request();
        (r.variations, r.intent, r.prompt) = (asked, Intent::Fill, "grass".into());
        let out = generate(Provider::Fal, KEY, &Endpoint::mock(&base).unwrap(), &r, &ctl).unwrap();
        assert_eq!((out.len(), gets.load(std::sync::atomic::Ordering::SeqCst)), (fetched, fetched), "asked {asked}, listed {listed}");
    }
}

/// The header's size is checked before anything is decoded: 4096 px a side and no more.
#[test]
fn a_reply_image_is_capped_per_side() {
    for (w, h, ok) in [(4096, 1, true), (1, 4096, true), (4097, 1, false), (1, 4097, false)] {
        let png = png_encode(w, h, 3, &vec![7; w * h * 3]).unwrap();
        let base = serve(move |_, _, _| openai_image(png.clone()));
        assert_eq!(run(Provider::OpenAi, &base).is_ok(), ok, "{w}×{h}");
    }
}

#[test]
fn a_key_echoed_in_an_error_is_redacted() {
    let base =
        serve(|_, _, _| http("401 Unauthorized", "application/json", json!({"message": format!("key {KEY} is invalid")}).to_string().as_bytes()));
    for p in ALL {
        let e = run(p, &base).unwrap_err();
        assert!(!e.to_string().contains(KEY) && !e.to_string().contains(&KEY[..12]), "{p:?}: {e}");
    }
}

#[test]
fn replies_that_are_not_readable_pictures_are_named() {
    let jpeg = b"\xff\xd8\xff\xe0\0\x10JFIF\0".to_vec();
    let cases: Vec<(Answer, &str)> = vec![
        (openai_image(jpeg), "JPEG"),
        (openai_image(b"GIF89a....".to_vec()), "not a PNG"),
        (openai_image(Vec::new()), "not a PNG"),
        (http("200 OK", "application/json", br#"{"data": [{"b64_json": "***not base64***"}]}"#), "unreadable image data"),
        (http("200 OK", "application/json", br#"{"artifacts": []}"#), "no images"),
        (http("200 OK", "text/html", b"<html>maintenance</html>"), "unreadable reply"),
        (openai_image(png_claiming(100_000, 100_000)), "100000"),
        (openai_image(png_claiming(0, 7)), "PNG"),
        (openai_image(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR garbage".to_vec()), "PNG"),
    ];
    for (i, (a, want)) in cases.into_iter().enumerate() {
        let a = std::sync::Mutex::new(Some(a));
        let base = serve(move |_, _, _| a.lock().unwrap().take().unwrap_or_else(|| http("500 Gone", "text/plain", b"once")));
        let e = run(Provider::OpenAi, &base).unwrap_err();
        assert!(matches!(&e, GenError::Provider(m) if m.contains(want)), "case {i}: want {want:?}, got {e:?}");
    }
    // truncated real PNG
    let png = png_encode(8, 8, 3, &[90; 8 * 8 * 3]).unwrap();
    let cut = png[..png.len() / 2].to_vec();
    let base = serve(move |_, _, _| openai_image(cut.clone()));
    assert!(matches!(run(Provider::OpenAi, &base), Err(GenError::Provider(_))));
}

/// BFL downloads its result from an address it hands back: the raw bytes there are checked too.
#[test]
fn a_downloaded_result_that_is_unreadable_or_missing_is_an_error() {
    for (sample, want) in [(http("200 OK", "image/jpeg", b"\xff\xd8\xff\xdb rest"), "JPEG"), (http("404 Not Found", "text/plain", b"expired"), "404")]
    {
        let sample = std::sync::Mutex::new(Some(sample));
        let base = serve(move |method, path, base| match (method, path) {
            ("POST", _) => {
                http("200 OK", "application/json", json!({"id": "1", "polling_url": format!("{base}/v1/get_result?id=1")}).to_string().as_bytes())
            }
            ("GET", p) if p.starts_with("/v1/get_result") => http(
                "200 OK",
                "application/json",
                json!({"status": "Ready", "result": {"sample": format!("{base}/sample.png")}}).to_string().as_bytes(),
            ),
            _ => sample.lock().unwrap().take().unwrap_or_else(|| http("410 Gone", "text/plain", b"once")),
        });
        let e = run(Provider::Bfl, &base).unwrap_err();
        assert!(matches!(&e, GenError::Provider(m) if m.contains(want)), "{want}: {e:?}");
    }
    // result address elsewhere: not followed
    let base = serve(|method, _, _| match method {
        "POST" => http("200 OK", "application/json", br#"{"polling_url": "http://203.0.113.9/steal"}"#),
        _ => http("500 No", "text/plain", b"unexpected"),
    });
    assert!(matches!(run(Provider::Bfl, &base), Err(GenError::Provider(m)) if m.contains("unexpected address")));
}

/// A reply over the read cap stops the read with an error instead of buffering it all.
#[test]
fn an_oversized_reply_is_refused() {
    let n = MAX_RESPONSE + (4 << 20);
    let base = serve(move |_, _, _| Answer::Stream {
        head: format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n").into_bytes(),
        n,
    });
    let e = run(Provider::OpenAi, &base).unwrap_err();
    assert!(matches!(&e, GenError::Network(m) if m.contains("MB")), "{e:?}");
    // same without a length (read to close)
    let base =
        serve(move |_, _, _| Answer::Stream { head: b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n".to_vec(), n });
    assert!(matches!(run(Provider::OpenAi, &base), Err(GenError::Network(m)) if m.contains("MB")));
}

#[test]
fn a_truncated_or_silent_reply_is_a_network_error() {
    let base = serve(|_, _, _| Answer::Raw(b"HTTP/1.1 200 OK\r\nContent-Length: 5000\r\n\r\n{\"id\":".to_vec()));
    assert!(matches!(run(Provider::Bfl, &base), Err(GenError::Network(_))));
    // connection closes without a word
    let base = serve(|_, _, _| Answer::Raw(Vec::new()));
    assert!(matches!(run(Provider::OpenAi, &base), Err(GenError::Network(_))));
}

/// A POST that never arrived is tried once more, and only after asking again: a yes given before the first try does
/// not cover the second.
#[test]
fn a_post_is_sent_again_only_if_it_may_still_be_sent() {
    // nothing listens here: the connection is refused, so nothing was delivered
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let at = Endpoint::mock(&format!("http://127.0.0.1:{port}")).unwrap();
    let r = request();
    for p in [Provider::OpenAi, Provider::Bfl, Provider::Fal] {
        for yeses in [1, 2] {
            let cancel = AtomicBool::new(false);
            let ctl = Control { cancel: &cancel, stall: Duration::from_secs(10), deadline: Duration::from_secs(30), journal: None };
            let asked = std::cell::Cell::new(0);
            let may_post = || {
                asked.set(asked.get() + 1);
                asked.get() <= yeses
            };
            let models = models_for(p, r.intent);
            let post = Posting { models: &models, may_post: &may_post, stopping: &|| false, abort_unsent: &cancel };
            let out = post_generation(p, KEY, &at, &r, &ctl, &post);
            assert_eq!(asked.get(), 2, "{p:?}");
            if yeses == 1 {
                assert_eq!(out.error, Some(GenError::Cancelled), "{p:?}");
            } else {
                assert!(matches!(&out.error, Some(GenError::Network(m)) if m.contains("tried 2 times")), "{p:?}: {:?}", out.error);
            }
        }
    }
}

/// Cancel between the yes and the upload: the request never leaves.
#[test]
fn a_generation_cancelled_before_it_has_left_is_not_sent() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let at = Endpoint::mock(&format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port())).unwrap();
    let r = request();
    for p in [Provider::OpenAi, Provider::Bfl, Provider::Fal] {
        let (never, cancel) = (AtomicBool::new(false), AtomicBool::new(false));
        let ctl = Control { cancel: &never, stall: Duration::from_secs(10), deadline: Duration::from_secs(30), journal: None };
        // the yes is given, and Cancel is pressed right after it
        let may_post = || !cancel.swap(true, std::sync::atomic::Ordering::Relaxed);
        let models = models_for(p, r.intent);
        let post = Posting { models: &models, may_post: &may_post, stopping: &|| false, abort_unsent: &cancel };
        let out = post_generation(p, KEY, &at, &r, &ctl, &post);
        assert_eq!(out.error, Some(GenError::Cancelled), "{p:?}");
        assert!(listener.accept().is_err(), "{p:?}: something connected");
    }
}

/// An address from a record is read with the key: fal's goes to its queue alone.
#[test]
fn a_fal_record_cannot_send_the_key_to_another_of_its_hosts() {
    let cancel = AtomicBool::new(false);
    let ctl = Control { cancel: &cancel, stall: Duration::from_secs(10), deadline: Duration::from_secs(30), journal: None };
    let addresses = json!({"status": "https://v3.fal.media/status", "response": "https://queue.fal.run/response"});
    let on_record = Accepted { addresses: &addresses, asked: 1, age: Duration::ZERO };
    let out = fetch_result(Provider::Fal, "k", &Endpoint::real(Provider::Fal), 0, &on_record, &ctl);
    assert!(out.error.is_some_and(|e| e.to_string().contains("not the service's")) && out.images.is_empty());
}

/// A reply none of whose pictures can be taken from it was paid for and holds nothing: it is recorded as failed and
/// billed, not as received.
#[test]
fn a_reply_with_only_unreadable_pictures_is_recorded_as_paid_for() {
    struct Ends(std::sync::Mutex<Vec<String>>);
    impl Journal for Ends {
        fn sending(&self, _: u32, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn accepted(&self, _: u32, _: &Value) {}
        fn replied(&self, _: u32, _: &[u8]) {}
        fn picture(&self, _: u32, _: u32, _: &[u8]) {
            self.0.lock().unwrap().push("picture".into());
        }
        fn received(&self, _: u32) {
            self.0.lock().unwrap().push("received".into());
        }
        fn failed(&self, _: u32, _: &GenError, billed: Billed) {
            self.0.lock().unwrap().push(format!("failed {billed:?}"));
        }
        fn gone(&self, _: u32) {}
    }
    let base = serve(|_, _, _| http("200 OK", "application/json", br#"{"data":[{"b64_json":"!!!"}]}"#));
    let ends = Ends(Default::default());
    let cancel = AtomicBool::new(false);
    let ctl = Control { cancel: &cancel, stall: Duration::from_secs(10), deadline: Duration::from_secs(30), journal: Some(&ends) };
    assert!(generate(Provider::OpenAi, KEY, &Endpoint::mock(&base).unwrap(), &request(), &ctl).is_err());
    assert_eq!(*ends.0.lock().unwrap(), ["failed Yes"]);
}
