//! End-to-end tests against in-process servers on 127.0.0.1 (no external network).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use super::*;

#[derive(Debug, Clone)]
struct Req {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Req {
    fn header(&self, n: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.as_str())
    }
}

fn read_req(s: impl Read) -> Option<Req> {
    let mut r = BufReader::new(s);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let mut it = line.split_whitespace();
    let (method, target) = (it.next()?.to_string(), it.next()?.to_string());
    let mut headers = Vec::new();
    loop {
        let mut l = String::new();
        r.read_line(&mut l).ok()?;
        let l = l.trim_end();
        if l.is_empty() {
            break;
        }
        let (k, v) = l.split_once(':')?;
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    let len: usize = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
    let mut body = vec![0; len];
    r.read_exact(&mut body).ok()?;
    Some(Req { method, target, headers, body })
}

fn response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n", body.len());
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    let mut out = out.into_bytes();
    out.extend_from_slice(body);
    out
}

type Handler = Arc<dyn Fn(Req) -> Vec<u8> + Send + Sync>;

/// Serve `n` connections with `handler`; the requests seen are collected.
fn serve(n: usize, handler: impl Fn(Req) -> Vec<u8> + Send + Sync + 'static) -> (u16, Arc<Mutex<Vec<Req>>>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let handler: Handler = Arc::new(handler);
    let h = std::thread::spawn(move || {
        for _ in 0..n {
            let Ok((mut s, _)) = listener.accept() else { return };
            let Some(req) = read_req(&mut s) else { continue };
            seen2.lock().unwrap().push(req.clone());
            let _ = s.write_all(&handler(req));
        }
    });
    (port, seen, h)
}

fn client() -> Client {
    Client::new(ClientConfig { stall_timeout: Duration::from_secs(5), ..ClientConfig::default() }).unwrap()
}

#[test]
fn get_json_gzip_and_user_agent() {
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(br#"{"version":"1.2.3"}"#).unwrap();
    let gz = gz.finish().unwrap();
    let (port, seen, h) = serve(1, move |_| response("200 OK", &[("Content-Encoding", "gzip"), ("Content-Type", "application/json")], &gz));
    #[derive(serde::Deserialize)]
    struct V {
        version: String,
    }
    let v: V = client().get(&format!("http://127.0.0.1:{port}/api/server/version")).send().unwrap().error_for_status().unwrap().json().unwrap();
    assert_eq!(v.version, "1.2.3");
    h.join().unwrap();
    let req = seen.lock().unwrap()[0].clone();
    assert_eq!(req.header("user-agent"), Some(user_agent().as_str()));
    assert!(user_agent().starts_with(lcc_brand::BINARY));
    assert_eq!(req.header("accept-encoding"), Some("gzip"));
}

#[test]
fn methods_and_bodies() {
    let (port, seen, h) = serve(4, |r| response("200 OK", &[], &r.body));
    let c = client();
    let base = format!("http://127.0.0.1:{port}/x");
    assert_eq!(c.post(&base).json(&serde_json::json!({"a": 1})).send().unwrap().text().unwrap(), r#"{"a":1}"#);
    assert_eq!(c.put(&base).body("text/plain", b"put".to_vec()).send().unwrap().bytes().unwrap(), b"put");
    assert_eq!(c.patch(&base).json(&[1, 2]).send().unwrap().text().unwrap(), "[1,2]");
    let r = c.delete(&base).send().unwrap();
    assert!(r.is_success());
    h.join().unwrap();
    let seen = seen.lock().unwrap();
    let methods: Vec<&str> = seen.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(methods, ["POST", "PUT", "PATCH", "DELETE"]);
    assert_eq!(seen[0].header("content-type"), Some("application/json"));
}

#[test]
fn error_status_and_bad_headers() {
    let (port, _, h) = serve(1, |_| response("404 Not Found", &[], b"nope"));
    let e = client().get(&format!("http://127.0.0.1:{port}/")).send().unwrap().error_for_status().unwrap_err();
    assert_eq!(e, NetError::Status { code: 404, reason: "Not Found".into() });
    h.join().unwrap();
    let e = client().get("http://127.0.0.1:1/").header("X", "a\r\nInjected: 1").send().unwrap_err();
    assert!(matches!(e, NetError::BadHeader(_)));
    assert!(!e.to_string().contains("Injected"));
}

#[test]
fn header_and_content_type_values_are_checked_before_sending() {
    // hostile body content type is rejected before sending
    {
        for ct in ["text/plain\r\nX-Injected: 1", "text/plain\nX: 1", "a\0b", "a\x0bb", "a\x7fb", "a\u{85}b"] {
            let e = client().post("http://127.0.0.1:1/").body(ct, b"x".to_vec()).send().unwrap_err();
            assert!(matches!(e, NetError::BadHeader(_)), "{ct:?}: {e:?}");
        }
    }
    // header values with other control chars are rejected
    {
        for v in ["a\x01b", "a\x1bb", "a\x7fb"] {
            let e = client().get("http://127.0.0.1:1/").header("X", v).send().unwrap_err();
            assert!(matches!(e, NetError::BadHeader(_)), "{v:?}");
        }
        let e = client().get("http://127.0.0.1:1/").bearer("tok\r\nX: 1").send().unwrap_err();
        assert!(matches!(e, NetError::BadHeader(_)));
    }
    // ordinary content type with params and tab is sent
    {
        let (port, seen, h) = serve(1, |r| response("200 OK", &[], &r.body));
        let ct = "text/plain;\tcharset=utf-8";
        let r = client().post(&format!("http://127.0.0.1:{port}/")).body(ct, b"ok".to_vec()).send().unwrap();
        assert_eq!(r.bytes().unwrap(), b"ok");
        h.join().unwrap();
        assert_eq!(seen.lock().unwrap()[0].header("content-type"), Some(ct));
    }
}

#[test]
fn multipart_upload_streams_with_progress() {
    let dir = tempdir("mp");
    let file = dir.join("photo.jpg");
    std::fs::write(&file, vec![0xAB; 300_000]).unwrap();
    let (port, seen, h) = serve(1, |r| response("201 Created", &[], format!("{}", r.body.len()).as_bytes()));
    let form = Multipart::new().text("deviceAssetId", "abc").file("assetData", "photo.jpg", "image/jpeg", &file).unwrap();
    let expected = form.len();
    let mut calls = 0u32;
    let mut last = (0, None);
    let mut progress = |s: u64, t: Option<u64>| {
        calls += 1;
        last = (s, t);
    };
    let r = client().post(&format!("http://127.0.0.1:{port}/api/assets")).multipart(form).progress(&mut progress).send().unwrap();
    assert_eq!(r.status, 201);
    assert_eq!(r.text().unwrap(), expected.to_string());
    assert!(calls > 1);
    assert_eq!(last, (expected, Some(expected)));
    h.join().unwrap();
    let req = seen.lock().unwrap()[0].clone();
    assert!(req.header("content-type").unwrap().starts_with("multipart/form-data; boundary="));
    let body = String::from_utf8_lossy(&req.body);
    assert!(body.contains("name=\"assetData\"; filename=\"photo.jpg\""));
    let _ = std::fs::remove_dir_all(dir);
}

/// A body streamed from a reader goes out whole with its length and content type, with progress;
/// a reader shorter or longer than announced fails the request.
#[test]
fn a_reader_body_streams_and_a_wrong_length_fails() {
    let (port, seen, h) = serve(1, |r| response("200 OK", &[], format!("{}", r.body.len()).as_bytes()));
    let data = vec![0x5Au8; 200_000];
    let mut last = (0, None);
    let mut progress = |s: u64, t: Option<u64>| last = (s, t);
    let r = client()
        .put(&format!("http://127.0.0.1:{port}/up"))
        .body_reader("image/x-raw", Box::new(std::io::Cursor::new(data.clone())), 200_000)
        .progress(&mut progress)
        .send()
        .unwrap();
    assert_eq!(r.text().unwrap(), "200000");
    assert_eq!(last, (200_000, Some(200_000)));
    h.join().unwrap();
    let req = seen.lock().unwrap()[0].clone();
    assert_eq!(req.header("content-type"), Some("image/x-raw"));
    assert_eq!(req.body, data);
    for (have, said) in [(10usize, 20u64), (30, 20)] {
        let (port, _, h) = serve(1, |_| response("200 OK", &[], b""));
        let r = client().put(&format!("http://127.0.0.1:{port}/up")).body_reader("x/y", Box::new(std::io::Cursor::new(vec![1u8; have])), said).send();
        assert!(matches!(&r, Err(NetError::Io(_))), "{have} bytes said to be {said}: {r:?}");
        drop(h);
    }
    // a content type that can't be sent is refused before connecting
    let r = client().put("http://127.0.0.1:9/").body_reader("a\r\nb", Box::new(std::io::empty()), 0).send();
    assert!(matches!(r, Err(NetError::BadHeader(_))), "{r:?}");
}

#[test]
fn redirects_keep_credentials_on_the_origin_only() {
    let (other, other_seen, h2) = serve(1, |_| response("200 OK", &[], b"elsewhere"));
    let (port, seen, h1) = serve(2, move |r| {
        if r.target == "/a" {
            response("302 Found", &[("Location", "/b")], b"")
        } else {
            response("307 Temporary Redirect", &[("Location", &format!("http://localhost:{other}/c"))], b"")
        }
    });
    let r = client().post(&format!("http://127.0.0.1:{port}/a")).bearer("s3cret-token").header("X-Api-Key", "k3y").json(&1).send().unwrap();
    assert_eq!(r.text().unwrap(), "elsewhere");
    h1.join().unwrap();
    h2.join().unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen[1].method, "GET"); // 302 after POST becomes GET
    assert!(seen[1].header("authorization").is_some());
    let other_seen = other_seen.lock().unwrap();
    assert_eq!(other_seen[0].target, "/c");
    assert!(other_seen[0].header("authorization").is_none());
    assert!(other_seen[0].header("x-api-key").is_none());
}

#[test]
fn too_many_redirects() {
    let (port, _, h) = serve(3, |_| response("302 Found", &[("Location", "/loop")], b""));
    let c = Client::new(ClientConfig { max_redirects: 2, ..ClientConfig::default() }).unwrap();
    assert!(matches!(c.get(&format!("http://127.0.0.1:{port}/")).send(), Err(NetError::Redirect(_))));
    h.join().unwrap();
}

#[test]
fn stall_timeout_and_cancel() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (release, done) = std::sync::mpsc::channel::<()>();
    let h = std::thread::spawn(move || {
        let mut held = Vec::new();
        for _ in 0..2 {
            if let Ok((s, _)) = listener.accept() {
                held.push(s); // never answer
            }
        }
        let _ = done.recv(); // hold the connections open until the client has given up on both
    });
    let c = Client::new(ClientConfig { stall_timeout: Duration::from_millis(200), ..ClientConfig::default() }).unwrap();
    let t = std::time::Instant::now();
    assert_eq!(c.get(&format!("http://127.0.0.1:{port}/")).send().unwrap_err(), NetError::Stalled);
    assert!(t.elapsed() < Duration::from_secs(60), "hung, not just slow");

    let c = Client::new(ClientConfig { stall_timeout: Duration::from_secs(60), ..ClientConfig::default() }).unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let f2 = flag.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(80));
        f2.store(true, Ordering::Relaxed);
    });
    let t = std::time::Instant::now();
    assert_eq!(c.get(&format!("http://127.0.0.1:{port}/")).cancel(flag).send().unwrap_err(), NetError::Cancelled);
    assert!(t.elapsed() < Duration::from_secs(60), "hung, not just slow");
    drop(release);
    h.join().unwrap();
}

#[test]
fn connect_failure_is_an_error() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port(); // closed again
    assert!(matches!(client().get(&format!("http://127.0.0.1:{port}/")).send(), Err(NetError::Connect(_))));
}

#[test]
fn http_proxy_gets_absolute_form() {
    let (port, seen, h) = serve(1, |_| response("200 OK", &[], b"via proxy"));
    let c = Client::new(ClientConfig { proxy: Some(format!("http://127.0.0.1:{port}")), ..ClientConfig::default() }).unwrap();
    assert_eq!(c.get("http://photos.invalid:2283/api/x?k=v").send().unwrap().text().unwrap(), "via proxy");
    h.join().unwrap();
    assert_eq!(seen.lock().unwrap()[0].target, "http://photos.invalid:2283/api/x?k=v");
    assert!(Client::new(ClientConfig { proxy: Some("https://p".into()), ..ClientConfig::default() }).is_err());
}

#[test]
fn chunked_and_truncated_bodies() {
    let (port, _, h) = serve(2, |r| {
        if r.target == "/chunked" {
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n".to_vec()
        } else {
            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort".to_vec()
        }
    });
    assert_eq!(client().get(&format!("http://127.0.0.1:{port}/chunked")).send().unwrap().text().unwrap(), "abcde");
    assert!(client().get(&format!("http://127.0.0.1:{port}/short")).send().unwrap().bytes().is_err());
    h.join().unwrap();
}

#[test]
fn body_cap() {
    let (port, _, h) = serve(1, |_| response("200 OK", &[], &[1u8; 5000]));
    let c = Client::new(ClientConfig { max_body: 1000, ..ClientConfig::default() }).unwrap();
    assert_eq!(c.get(&format!("http://127.0.0.1:{port}/")).send().unwrap().bytes().unwrap_err(), NetError::TooLarge(1000));
    h.join().unwrap();
}

fn tempdir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lcc-net-test-{tag}-{}-{:?}", std::process::id(), std::thread::current().id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

fn range_server(data: Vec<u8>, n: usize) -> (u16, Arc<Mutex<Vec<Req>>>, JoinHandle<()>) {
    serve(n, move |r| {
        match r.header("range").and_then(|v| v.strip_prefix("bytes=")).and_then(|v| v.strip_suffix('-')).and_then(|v| v.parse::<usize>().ok()) {
            Some(start) if start < data.len() => {
                let cr = format!("bytes {start}-{}/{}", data.len() - 1, data.len());
                response("206 Partial Content", &[("Content-Range", &cr)], &data[start..])
            }
            _ => response("200 OK", &[], &data),
        }
    })
}

/// A download into a library on an SMB share (issue #1407), where the full flush is refused.
#[test]
fn a_download_is_kept_where_the_full_flush_is_refused() {
    let data = vec![7u8; 4096];
    let dir = tempdir("dl-smb");
    let dest = dir.join("original.raw");
    let (port, _seen, h) = range_server(data.clone(), 1);
    let _smb = lcc_sysmem::full_sync_unsupported();
    let before = lcc_sysmem::plain_fsyncs_on_this_thread();
    client().download(&format!("http://127.0.0.1:{port}/m"), &dest, DownloadOptions::default()).unwrap();
    h.join().unwrap();
    assert_eq!(lcc_sysmem::plain_fsyncs_on_this_thread() - before, 1);
    assert_eq!(std::fs::read(&dest).unwrap(), data);
}

#[test]
fn download_resumes_and_verifies() {
    let data: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let sha = sha256_hex(&data);
    let dir = tempdir("dl");
    let dest = dir.join("model.bin");
    std::fs::write(dir.join("model.bin.part"), &data[..80_000]).unwrap();
    let (port, seen, h) = range_server(data.clone(), 1);
    let mut last = 0;
    let mut progress = |s: u64, _t: Option<u64>| last = s;
    let opts =
        DownloadOptions { size: Some(data.len() as u64), sha256: Some(sha.to_uppercase()), progress: Some(&mut progress), ..Default::default() };
    let got = client().download(&format!("http://127.0.0.1:{port}/m"), &dest, opts).unwrap();
    h.join().unwrap();
    assert_eq!(got, Downloaded { bytes: data.len() as u64, sha256: sha.clone() });
    assert_eq!(last, data.len() as u64);
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    assert!(!dir.join("model.bin.part").exists());
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].header("range"), Some("bytes=80000-"));
    assert_eq!(seen[0].header("accept-encoding"), Some("identity"));

    // a wrong hash deletes the part file and keeps no file under the real name
    let dest2 = dir.join("bad.bin");
    let (port, _, h) = range_server(data.clone(), 1);
    let opts = DownloadOptions { sha256: Some("00".repeat(32)), ..Default::default() };
    assert!(matches!(client().download(&format!("http://127.0.0.1:{port}/m"), &dest2, opts), Err(NetError::Verify(_))));
    h.join().unwrap();
    assert!(!dest2.exists() && !dir.join("bad.bin.part").exists());

    // a cap smaller than the file
    let (port, _, h) = range_server(data, 1);
    let opts = DownloadOptions { max_size: 1000, ..Default::default() };
    assert!(matches!(client().download(&format!("http://127.0.0.1:{port}/m"), &dir.join("big.bin"), opts), Err(NetError::TooLarge(_))));
    h.join().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

// --- TLS -------------------------------------------------------------------------------------

/// A test CA and a `localhost`/127.0.0.1 leaf it signed (P-256, valid until 2126), generated with
/// openssl for these tests only.
const CA_B64: &str = "MIIBjDCCATGgAwIBAgIUabPpTeBrc750uF10VHKviz4AX94wCgYIKoZIzj0EAwIwEjEQMA4GA1UEAwwHVGVzdCBDQTAgFw0yNjEwMTAwMDA1NDlaGA8yMTI2MDkxNjAwMDU0OVowEjEQMA4GA1UEAwwHVGVzdCBDQTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABB+i1UqTwg54S6Ef3QlGtBCju6tkmrJoeDPLw4AYwvfr07fhEP2asbQew8dGE8EspL4KyYwnTtsBEcocsbAah4ujYzBhMB0GA1UdDgQWBBSqjOvGOiSW/kbE/YVt+Q3Qlm7bEzAfBgNVHSMEGDAWgBSqjOvGOiSW/kbE/YVt+Q3Qlm7bEzAPBgNVHRMBAf8EBTADAQH/MA4GA1UdDwEB/wQEAwICBDAKBggqhkjOPQQDAgNJADBGAiEAzHuuueM9+8Laj3rzm9LfkZuBS5cDoVwxlYPlHsfUvmYCIQDGh047dSWnC7wIfN+bryPuQ7wg023H9UdDlMBMsHDV+w==";
const LEAF_B64: &str = "MIIBqTCCAU6gAwIBAgIUHPx6OQjNVD01xDDk464Uj1xwmzcwCgYIKoZIzj0EAwIwEjEQMA4GA1UEAwwHVGVzdCBDQTAgFw0yNjEwMTAwMDA1NDlaGA8yMTI2MDkxNjAwMDU0OVowFDESMBAGA1UEAwwJbG9jYWxob3N0MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEFPSyEHSnzWNFWHjo6Fsccp8IUISLOIv2JcW4dwim6VlrvmcgH4fSRtMLq9JDbrs7eGp5J/7qj5VL3iqt4kGTI6N+MHwwGgYDVR0RBBMwEYIJbG9jYWxob3N0hwR/AAABMAkGA1UdEwQCMAAwEwYDVR0lBAwwCgYIKwYBBQUHAwEwHQYDVR0OBBYEFIkl10ciEZxIBMwplQXH2M/FHL6EMB8GA1UdIwQYMBaAFKqM68Y6JJb+RsT9hW35DdCWbtsTMAoGCCqGSM49BAMCA0kAMEYCIQCGcYFLw3UXrn8ea/Hfn4plLzgTQLoQzYhaA86WzbiexQIhAM/ozbpH7BFWxXjrbJfUwlFZ5A6k670RBOEwjjudfnO4";
const KEY_B64: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgP7on22FsY1CzXydImw0X41brmtJ52CZx4n9+5T6HDV+hRANCAAQU9LIQdKfNY0VYeOjoWxxynwhQhIs4i/Ylxbh3CKbpWWu+ZyAfh9JG0wur0kNuuzt4ankn/uqPlUveKq3iQZMj";

/// More certificates made with openssl for these tests only (P-256 unless named RSA, which is
/// 2048-bit): a second CA with an expired leaf and one for another host, a self-signed leaf, and an
/// RSA CA with a leaf it signed. The long-lived ones run until 2125 or 2126.
const CA2_B64: &str = "MIIBjzCCATWgAwIBAgIUYI4vg6pfUBJ7fkvTavbJvy8KzhIwCgYIKoZIzj0EAwIwFDESMBAGA1UEAwwJVGVzdCBDQSAyMCAXDTI2MDEwMTAwMDAwMFoYDzIxMjYwMTAxMDAwMDAwWjAUMRIwEAYDVQQDDAlUZXN0IENBIDIwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAATEBYrJdxIMnJpKODIbj8rI4oCfFJYuX3fqlNSWyKdu0X+5XX9rc2ia4ZeLhqSp7TJ6HXavGG0qQhINiPP9RPcio2MwYTAdBgNVHQ4EFgQURnSSM6qfMlewZrXZEOiHUvXG6JUwHwYDVR0jBBgwFoAURnSSM6qfMlewZrXZEOiHUvXG6JUwDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8EBAMCAQYwCgYIKoZIzj0EAwIDSAAwRQIhALF7P+CrnRzfzxqTaNgb1P9/51gD5a2iStAku6YcWi84AiBzcrd6wy3g7nETucetrKC16yUTghspXQrcJ+pnLCOCWg==";
const RSA_CA_B64: &str = "MIIDHzCCAgegAwIBAgIUOgGuyT/iJ5kbcYT+iFGlAnx0+egwDQYJKoZIhvcNAQELBQAwFjEUMBIGA1UEAwwLVGVzdCBSU0EgQ0EwIBcNMjYwMTAxMDAwMDAwWhgPMjEyNjAxMDEwMDAwMDBaMBYxFDASBgNVBAMMC1Rlc3QgUlNBIENBMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAzy2sNiWubvFFryjxz4Q8noytI90cQnKX+yjmMIrfaOSTR4GjWDNvSwwqCbEBOdKDjfqHgjx22RNcunoC7XxPDEeCLm8iqu7uASPIfintaKttDYeWw9WgD+SsUx0uLlFhE88auEYzblbjfKdFOS1TUM/+7RteGsXaTEPTA4sXMNVSyga6/4uec9F1SPp89f2FLj7wbE29rFwb40a/HSVbpQyYD+H0MAKJ5qM2/YLr394FYlzFKghJLDDpurkioYq/dZpUkcUsSE8BlZSahLyup852aqeAO+A+ne9M7+RcRnzV3GyVaGL9TBYZ7oSeVUAFnC2g7Mz5JHrZcvvS3NKYawIDAQABo2MwYTAdBgNVHQ4EFgQUtcnaeUOoLdrO1a8P5FO6hYloJZMwHwYDVR0jBBgwFoAUtcnaeUOoLdrO1a8P5FO6hYloJZMwDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8EBAMCAQYwDQYJKoZIhvcNAQELBQADggEBAAhUVFA9zDPyHKrMHe0AdKgMs4oWfxmW+z7pRcYc3xlrNjqDylPtHJVRJXasksL37gi75iuVezpJ/fwB1+SPZn99nl7JM4zreFlEfNKfpiTC4zptchEKcJ78Ar1lx3PJ1LG74dWk6KZYkqbaLmMROVlTC4k5TcSzMklQSif7BnH24OU2RRcX+68B0RksEca/jii8ORItVgaFqcK0lHMCISh6LF0HfCty4RbPKygiJ5a3M+auRwwJgItri1vdL9J58v5/C8RMW9xpxQv6jKYlxlJQcqhXmx2uB++48cOJAB2JblvBXbUL3Yc3aWR++hpGQEaIpqkYXVPBnxEJP5zWyTA=";
const EXPIRED_B64: &str = "MIIBojCCAUmgAwIBAgIUa6zf/nazu891I7zuuBUOvZafewcwCgYIKoZIzj0EAwIwFDESMBAGA1UEAwwJVGVzdCBDQSAyMB4XDTI2MDEwMTAwMDAwMFoXDTI2MDEwMjAwMDAwMFowDzENMAsGA1UEAwwEbGVhZjBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABM4FVUlphuKFGJSaFi9MuUHQlMoi0vh/+Rz1CGZ5aJB+HeB9yG6vqOksRy04eV/VhC0Tz16JDP+Ek6z/tq1TIsmjfjB8MBoGA1UdEQQTMBGCCWxvY2FsaG9zdIcEfwAAATAJBgNVHRMEAjAAMBMGA1UdJQQMMAoGCCsGAQUFBwMBMB0GA1UdDgQWBBRj6QFOUk6Yj0tWQY2zlXkhzFM0ozAfBgNVHSMEGDAWgBRGdJIzqp8yV7BmtdkQ6IdS9cbolTAKBggqhkjOPQQDAgNHADBEAiAKt+dKN84Q7fCVLjs0vNMEiQvwU0soEe7lZJEdInrM8wIgZNIDDXPGH4++IpjBQapr/0AdhCiqmVvrj0anjFDJOJU=";
const EXPIRED_KEY_B64: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgOeyOvctZ+UCOLnES8RqJ4GFAlTVK1bWS+aNJP4EsWSGhRANCAATOBVVJaYbihRiUmhYvTLlB0JTKItL4f/kc9QhmeWiQfh3gfchur6jpLEctOHlf1YQtE89eiQz/hJOs/7atUyLJ";
const WRONG_HOST_B64: &str = "MIIBojCCAUmgAwIBAgIUa6zf/nazu891I7zuuBUOvZafewgwCgYIKoZIzj0EAwIwFDESMBAGA1UEAwwJVGVzdCBDQSAyMCAXDTI2MDEwMTAwMDAwMFoYDzIxMjUwMTAxMDAwMDAwWjAPMQ0wCwYDVQQDDARsZWFmMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEsxmi4o8tEQ2zVA0iePogvumQPILRFfd6ZmMlQR8xAkx5UWj0C1R9cnUrFKeOpKfh2CyeTH24bzJi6ql30H7bJKN8MHowGAYDVR0RBBEwD4INb3RoZXIuaW52YWxpZDAJBgNVHRMEAjAAMBMGA1UdJQQMMAoGCCsGAQUFBwMBMB0GA1UdDgQWBBR71CRP/5ndRv0uzUnFqC0IDO56eDAfBgNVHSMEGDAWgBRGdJIzqp8yV7BmtdkQ6IdS9cbolTAKBggqhkjOPQQDAgNHADBEAiBDlLHVK25dKve47A3vfZhS9XkK7kiDiq6hpDt7MhDi0AIgG2iNmwPLbC41O/+sK9JEHduuuF+cvtEVMfHgXe45oYI=";
const WRONG_HOST_KEY_B64: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgH33teqKm+gCjCWL8AYWPFbOoOeRs4TiMnyqc2nktOqKhRANCAASzGaLijy0RDbNUDSJ4+iC+6ZA8gtEV93pmYyVBHzECTHlRaPQLVH1ydSsUp46kp+HYLJ5MfbhvMmLqqXfQftsk";
const SELF_SIGNED_B64: &str = "MIIBrzCCAVSgAwIBAgIUFmPYUa6NKVCu8IHeJc88d1pDYhcwCgYIKoZIzj0EAwIwFDESMBAGA1UEAwwJbG9jYWxob3N0MCAXDTI2MDEwMTAwMDAwMFoYDzIxMjUwMTAxMDAwMDAwWjAUMRIwEAYDVQQDDAlsb2NhbGhvc3QwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAASsZigg4id2EelVojCAf3QQ53fHIZs9fZnjlwW4AxGZP7D3QR/GdLsT75dE+ERBnt/t9w1pr83GvIDcmn6l5xOoo4GBMH8wHQYDVR0OBBYEFIAruD348mscz9PB4CZPf4VHyhJQMB8GA1UdIwQYMBaAFIAruD348mscz9PB4CZPf4VHyhJQMBoGA1UdEQQTMBGCCWxvY2FsaG9zdIcEfwAAATAMBgNVHRMBAf8EAjAAMBMGA1UdJQQMMAoGCCsGAQUFBwMBMAoGCCqGSM49BAMCA0kAMEYCIQCVx4nWYPDYV4h5+6kOCgb/MYF9SbZRfxa0TMpDeS+FvwIhAL/5OKuUimOmYjDJdVXnHRCXA+D9NqMcwi3koU5rQVqr";
const SELF_SIGNED_KEY_B64: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgLRZHX8A41JZssDlsXPkITBvpgiFyIPekBJVOXdwyvbOhRANCAASsZigg4id2EelVojCAf3QQ53fHIZs9fZnjlwW4AxGZP7D3QR/GdLsT75dE+ERBnt/t9w1pr83GvIDcmn6l5xOo";
const RSA_LEAF_B64: &str = "MIIDMzCCAhugAwIBAgIUDf3oXZ077wEnVIuR0qYYeB0GY8EwDQYJKoZIhvcNAQELBQAwFjEUMBIGA1UEAwwLVGVzdCBSU0EgQ0EwIBcNMjYwMTAxMDAwMDAwWhgPMjEyNTAxMDEwMDAwMDBaMA8xDTALBgNVBAMMBGxlYWYwggEiMA0GCSqGSIb3DQEBAQUAA4IBDwAwggEKAoIBAQDa1RibIz7xsTO2ikFvMKhG4KNRhlapIsIZag5hUv2s+E43l04wX52IDSrpa1u4Kw14obwc2wj8oBQETtRbKyuEm1MV5H9XOxEwSjBi2ubTLl5M+BjPTBAQBS4dONRTycGhvZ800G3YyTnAOt9SEH48ex+DvjVjNQIOaKNqaL2cszQqKx72QmN8sOFHvqIgy5B/+Kwc/g++CQhmRNAcqA0MI2g6IQ/8AXtyYmL5NwJSYpYGpukE/cK/TyR+DOm2dPmgkphht7T2xEeJDrJGMIdhy/ADBb79ALj+pK9I3o0EvnHQobfIxxhirccadkERcWtcxQQJsrju7pJb43E8o8qbAgMBAAGjfjB8MBoGA1UdEQQTMBGCCWxvY2FsaG9zdIcEfwAAATAJBgNVHRMEAjAAMBMGA1UdJQQMMAoGCCsGAQUFBwMBMB0GA1UdDgQWBBQ5Ze/Agrk4ByHXDcm2moyK7xnyNzAfBgNVHSMEGDAWgBS1ydp5Q6gt2s7Vrw/kU7qFiWglkzANBgkqhkiG9w0BAQsFAAOCAQEAMQHfhdOiJXklnibkfbevPA8azI7lK7xNpNeavQjxEAb9GcEfSDC0K1dsjkpt1NYs10xCZhMKGNx+Ddb49+esUj073Ph9NFRmy53Y1Pl5kFdYFyQ5Ax/ZUj2I8OrcgrykEPfQaT/agP0g0pZsCz1ZsHbU/FAvrKnqr5quLdeXcRq9W89JCc8krRgYx2vcYyFpg5VCUjzH345tNEIV4JIwAjso2xtdgRNAGg9wNDcO5jZc7Cg+Qdw/iSk3t8sQ/jJz9b8yphlgWkD2bYqmnPuL0Pbm1l8HLqh3CWrNANIBAur8j9Od+yux3gJiF2ue0RokLf5By/D/GTEnR9tbFNcS5g==";
const RSA_LEAF_KEY_B64: &str = "MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQDa1RibIz7xsTO2ikFvMKhG4KNRhlapIsIZag5hUv2s+E43l04wX52IDSrpa1u4Kw14obwc2wj8oBQETtRbKyuEm1MV5H9XOxEwSjBi2ubTLl5M+BjPTBAQBS4dONRTycGhvZ800G3YyTnAOt9SEH48ex+DvjVjNQIOaKNqaL2cszQqKx72QmN8sOFHvqIgy5B/+Kwc/g++CQhmRNAcqA0MI2g6IQ/8AXtyYmL5NwJSYpYGpukE/cK/TyR+DOm2dPmgkphht7T2xEeJDrJGMIdhy/ADBb79ALj+pK9I3o0EvnHQobfIxxhirccadkERcWtcxQQJsrju7pJb43E8o8qbAgMBAAECggEAHDHwpax447MtMovFuonOZLN014Azkj9EOvoLOEb1IGAt08PO8zSem3T23nRSsPv7FFviXOVr1wDZE2UEv2pkhQVuQxfZwGd/43TrnxENRJBo3gnpSGxIdYf1VRaJZPJN3IUOCkQAoznqEvaC55Pwb+J9QQA06L9fsHOS+pbcN2AyiX5Zdmg15LU36kAz/Cj5xBqHVPT3vJMXAAXKZ5+qydBnJzWa/gx0UaQ2C8lpaSN741Lt68rrK575CkkwLhb6s7oDRzrfM/pdrbhdihcPMWWmx7b13rF4smU7kg4YKDeyfGxfxQVAvma7VBU4tkljj3xKPVWBUrQEgfoBHwBD4QKBgQDytpgo5yA7QBCnjiHQdWvQyxJYYXusdSyECRCtkgFeE3hr1o4E4CNwCcgDT9QTlBnuPwgI6nFXzxQzuFQZytyuh2g1vPE388JouANty0Fuz04kEI4H8pEDpG2pXVSWCgtpbsZgt12IIxDSOKV3LWKfEE9cCHRtP5eQPtx3wn7s7QKBgQDmz9VTxwxw2XROmXj6CoqesEhUecWr4NkDXDWjSXdvvrnAX06Uo5WyNkKVgWJKOXdvLttZ5aZHkmyFC/2eV8r1w4cQv8DWDvcl/8rGSRLz71u27RQ51yjIwnK/2Q4z6GRePMhqjNVwm40jm1dfrHPhfoxnE5AScHtKsYGa+kispwKBgQDLm8X1uj5dthbCmQdg2sBBfbm8DrszJ3Daqsgk83DWPLsuq+SjzmusF2iE7rjYW8uNA69320SOBxfJc36JzJZoiwsu2Xv6FjEmrAekWXhgvuOseX7Mx/5C8fNUuwi0fWSpY9ZjWC/Mfq4jzIVyfs5W5dXNPQJ+i3RX+4Pzq2PS2QKBgQDKSdCv0j4nEY6L7JpImsCO//UEhI0obLIF7eTcrWDOQRxPa7hVMWHbhQ6qNXFNmDwC59A7Y7ht9fjCSpYHFu68opdXqJd7hDY7yYmQay7/OALrubEGWHpYKYOkfLmj6MM+jIsiRzgxr0LtuBHFukD9mom3NUAJySdleVkb2Muk9QKBgDlpC6ZC6781d2K37r5me+s7LjNmuyCYUM/5+45nTElNpq+yo0qC0zhnItEJdOZYF4sbCE6sjzW5jD469OGDkfggC3TvbseyriGkacGCkJvN0OOAj2GEUuPctALuJtxVC92WeZx7nj9nmrHppxNqSnkMDiv2o02m/vML0X0hK0d0";

fn b64(s: &str) -> Vec<u8> {
    tls::base64_decode(s).unwrap()
}

fn tls_server_config() -> Arc<rustls::ServerConfig> {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(b64(LEAF_B64))], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(b64(KEY_B64))))
        .unwrap();
    Arc::new(config)
}

/// An HTTPS server for one connection that sends `reply` and then closes the socket, with a TLS
/// close_notify first or (as an on-path attacker or a middlebox cutting the stream would) without.
fn tls_reply_once(reply: &'static [u8], close_notify: bool) -> (u16, JoinHandle<()>) {
    let config = tls_server_config();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let Ok((s, _)) = listener.accept() else { return };
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let conn = rustls::ServerConnection::new(config).unwrap();
        let mut tls = rustls::StreamOwned::new(conn, s);
        if read_req(&mut tls).is_none() {
            return;
        }
        let _ = tls.write_all(reply);
        if close_notify {
            tls.conn.send_close_notify();
        }
        let _ = tls.flush();
        let _ = tls.sock.shutdown(std::net::Shutdown::Both);
    });
    (port, h)
}

fn pinned_tls_client() -> Client {
    let trust = Trust::new().with_pinned(Fingerprint::of(&b64(LEAF_B64)));
    Client::new(ClientConfig { trust, stall_timeout: Duration::from_secs(5), ..ClientConfig::default() }).unwrap()
}

/// A body that runs until the connection closes is whole only when the server says so with a TLS
/// close_notify: anyone on the path can cut the TCP stream at will.
#[test]
fn a_tls_body_cut_without_close_notify_is_an_error() {
    // cut: the body ends without close_notify
    let (port, h) = tls_reply_once(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nfirst half of the bo", false);
    let r = pinned_tls_client().get(&format!("https://localhost:{port}/x")).send().and_then(|r| r.bytes());
    h.join().unwrap();
    assert!(matches!(&r, Err(NetError::Tls(m)) if m.contains("close_notify")), "a cut body read as complete: {r:?}");
    // the same body closed properly is read whole
    let (port, h) = tls_reply_once(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nthe whole body", true);
    let r = pinned_tls_client().get(&format!("https://localhost:{port}/x")).send().and_then(|r| r.bytes());
    h.join().unwrap();
    assert_eq!(r.as_deref().ok(), Some(&b"the whole body"[..]), "{r:?}");
    // a body with a length is complete before any further read: a server that then drops the
    // connection without close_notify (common) is still fine
    let (port, h) = tls_reply_once(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nsecure", false);
    let r = pinned_tls_client().get(&format!("https://localhost:{port}/x")).send().and_then(|r| r.text());
    h.join().unwrap();
    assert_eq!(r.as_deref().ok(), Some("secure"), "{r:?}");
    // and so is a chunked one
    let (port, h) = tls_reply_once(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n6\r\nsecure\r\n0\r\n\r\n", false);
    let r = pinned_tls_client().get(&format!("https://localhost:{port}/x")).send().and_then(|r| r.text());
    h.join().unwrap();
    assert_eq!(r.as_deref().ok(), Some("secure"), "{r:?}");
}

/// The cut through `Client::download` with no expected size or hash (an Immich original, a plug-in
/// file): nothing is renamed into place.
#[test]
fn a_tls_download_cut_without_close_notify_is_never_renamed_into_place() {
    let dir = tempdir("dl-tls-cut");
    let dest = dir.join("original.jpg");
    let (port, h) = tls_reply_once(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nfirst half of the original", false);
    let r = pinned_tls_client().download(&format!("https://localhost:{port}/x"), &dest, DownloadOptions::default());
    h.join().unwrap();
    assert!(matches!(&r, Err(NetError::Tls(_))), "{r:?}");
    assert!(!dest.exists(), "a truncated download was renamed into place");
    // closed properly, the same download completes
    let (port, h) = tls_reply_once(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nthe whole original", true);
    let r = pinned_tls_client().download(&format!("https://localhost:{port}/x"), &dest, DownloadOptions::default());
    h.join().unwrap();
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(std::fs::read(&dest).unwrap(), b"the whole original");
    let _ = std::fs::remove_dir_all(dir);
}

/// An HTTPS server for `n` connections answering "secure".
fn tls_serve(n: usize) -> (u16, JoinHandle<()>) {
    tls_serve_config(tls_server_config(), n)
}

fn tls_serve_config(config: Arc<rustls::ServerConfig>, n: usize) -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        for _ in 0..n {
            let Ok((s, _)) = listener.accept() else { return };
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let conn = rustls::ServerConnection::new(config.clone()).unwrap();
            let mut tls = rustls::StreamOwned::new(conn, s);
            if read_req(&mut tls).is_some() {
                let _ = tls.write_all(&response("200 OK", &[], b"secure"));
                tls.conn.send_close_notify();
                let _ = tls.flush();
            }
        }
    });
    (port, h)
}

fn get_tls(trust: Trust, port: u16) -> Result<String, NetError> {
    let c = Client::new(ClientConfig { trust, stall_timeout: Duration::from_secs(5), ..ClientConfig::default() })?;
    c.get(&format!("https://localhost:{port}/")).send()?.text()
}

#[test]
fn tls_trust_ca_pin_and_tofu() {
    let leaf_fp = Fingerprint::of(&b64(LEAF_B64));
    let (port, h) = tls_serve(5);

    // untrusted: the error names the fingerprint
    match get_tls(Trust::new(), port) {
        Err(NetError::UntrustedCertificate { host, fingerprint }) => {
            assert_eq!(host, "localhost");
            assert_eq!(fingerprint, leaf_fp.to_string());
        }
        other => panic!("{other:?}"),
    }
    // the connection's own CA
    assert_eq!(get_tls(Trust::new().with_ca(&b64(CA_B64)).unwrap(), port).unwrap(), "secure");
    // a pinned fingerprint
    assert_eq!(get_tls(Trust::new().with_pinned(leaf_fp), port).unwrap(), "secure");
    // trust on first use: declined, then accepted (and pinned)
    assert!(matches!(get_tls(Trust::new().with_tofu(Arc::new(|_| false)), port), Err(NetError::UntrustedCertificate { .. })));
    let seen = Arc::new(Mutex::new(None));
    let s2 = seen.clone();
    let trust = Trust::new().with_tofu(Arc::new(move |info: &CertInfo| {
        *s2.lock().unwrap() = Some(info.fingerprint);
        true
    }));
    assert_eq!(get_tls(trust.clone(), port).unwrap(), "secure");
    assert_eq!(*seen.lock().unwrap(), Some(leaf_fp));
    assert_eq!(trust.pinned(), vec![leaf_fp]);
    h.join().unwrap();
}

type TestCert = (&'static str, &'static str);

/// An HTTPS server for `n` connections answering "secure" with this certificate and these TLS
/// versions. A client that refuses the certificate just ends its connection.
fn tls_serve_cert((cert, key): TestCert, versions: &[&'static rustls::SupportedProtocolVersion], n: usize) -> (u16, JoinHandle<()>) {
    tls_serve_provider(rustls_rustcrypto::provider(), (cert, key), versions, n)
}

fn tls_serve_provider(
    provider: rustls::crypto::CryptoProvider,
    (cert, key): TestCert,
    versions: &[&'static rustls::SupportedProtocolVersion],
    n: usize,
) -> (u16, JoinHandle<()>) {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(versions)
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(b64(cert))], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(b64(key))))
        .unwrap();
    tls_serve_config(Arc::new(config), n)
}

/// Why `trust` refuses the server: the reason the trust-on-first-use hook is shown.
fn refusal(trust: Trust, cert: TestCert) -> String {
    let (port, h) = tls_serve_cert(cert, rustls::ALL_VERSIONS, 1);
    let seen = Arc::new(Mutex::new(String::new()));
    let s2 = seen.clone();
    let trust = trust.with_tofu(Arc::new(move |info: &CertInfo| {
        *s2.lock().unwrap() = info.reason.clone();
        false
    }));
    let r = get_tls(trust, port);
    h.join().unwrap();
    assert!(matches!(r, Err(NetError::UntrustedCertificate { .. })), "the certificate was not refused: {r:?}");
    std::mem::take(&mut *seen.lock().unwrap())
}

#[test]
fn bad_certificates_are_refused_for_what_is_wrong_with_them() {
    let ca2 = || Trust::new().with_ca(&b64(CA2_B64)).unwrap();
    let expired = refusal(ca2(), (EXPIRED_B64, EXPIRED_KEY_B64));
    assert!(expired.to_lowercase().contains("expired"), "{expired}");
    let wrong = refusal(ca2(), (WRONG_HOST_B64, WRONG_HOST_KEY_B64));
    assert!(wrong.to_lowercase().contains("not valid for name"), "{wrong}");
    let self_signed = refusal(Trust::new(), (SELF_SIGNED_B64, SELF_SIGNED_KEY_B64));
    assert!(self_signed.contains("UnknownIssuer"), "{self_signed}");
    // signed by a CA, but not one this connection trusts
    let unknown = refusal(ca2(), (LEAF_B64, KEY_B64));
    assert!(unknown.contains("UnknownIssuer"), "{unknown}");
    // another certificate than the pinned one
    refusal(Trust::new().with_pinned(Fingerprint::of(&b64(LEAF_B64))), (SELF_SIGNED_B64, SELF_SIGNED_KEY_B64));
}

#[test]
fn a_pinned_self_signed_certificate_is_accepted() {
    let (port, h) = tls_serve_cert((SELF_SIGNED_B64, SELF_SIGNED_KEY_B64), rustls::ALL_VERSIONS, 1);
    let trust = Trust::new().with_pinned(Fingerprint::of(&b64(SELF_SIGNED_B64)));
    assert_eq!(get_tls(trust, port).unwrap(), "secure");
    h.join().unwrap();
}

#[test]
fn tls_1_2_and_1_3_connect_with_ecdsa_and_rsa_certificates() {
    for versions in [&[&rustls::version::TLS12], &[&rustls::version::TLS13]] {
        for (ca, cert) in [(CA_B64, (LEAF_B64, KEY_B64)), (RSA_CA_B64, (RSA_LEAF_B64, RSA_LEAF_KEY_B64))] {
            let (port, h) = tls_serve_cert(cert, versions, 1);
            let r = get_tls(Trust::new().with_ca(&b64(ca)).unwrap(), port);
            h.join().unwrap();
            assert_eq!(r.as_deref().ok(), Some("secure"), "{versions:?}: {r:?}");
        }
    }
}

/// The client offers several key exchange groups and a server picks one: each must work.
#[test]
fn every_key_exchange_group_connects() {
    let groups = rustls_rustcrypto::provider().kx_groups;
    assert!(groups.len() > 1, "{groups:?}");
    for group in groups {
        for versions in [&[&rustls::version::TLS12], &[&rustls::version::TLS13]] {
            let provider = rustls::crypto::CryptoProvider { kx_groups: vec![group], ..rustls_rustcrypto::provider() };
            let (port, h) = tls_serve_provider(provider, (LEAF_B64, KEY_B64), versions, 1);
            let r = get_tls(Trust::new().with_ca(&b64(CA_B64)).unwrap(), port);
            h.join().unwrap();
            assert_eq!(r.as_deref().ok(), Some("secure"), "{group:?} {versions:?}: {r:?}");
        }
    }
}

#[test]
fn ca_pem_is_accepted_and_one_without_certificates_is_refused() {
    let pem = format!("-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n", CA_B64);
    assert!(Trust::new().with_ca(pem.as_bytes()).is_ok());
    assert!(Trust::new().with_ca(b"-----BEGIN NOTHING-----\n-----END NOTHING-----\n").is_err());
}

// --- logs never carry secrets -----------------------------------------------------------------

struct Capture;
static LOGS: Mutex<String> = Mutex::new(String::new());

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        LOGS.lock().unwrap().push_str(&format!("{} {}\n", r.target(), r.args()));
    }
    fn flush(&self) {}
}

#[test]
fn secrets_never_reach_the_log_or_debug_output() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = log::set_logger(&Capture);
        log::set_max_level(log::LevelFilter::Trace);
    });
    let (port, _, h) = serve(1, |_| response("401 Unauthorized", &[("Set-Cookie", "session=c00kie-secret")], b""));
    let r = client()
        .get(&format!("http://127.0.0.1:{port}/api/x?key=share-secret"))
        .bearer("bearer-secret")
        .header("x-api-key", "apikey-secret")
        .send()
        .unwrap();
    let debug = format!("{r:?}");
    let err = r.error_for_status().unwrap_err().to_string();
    h.join().unwrap();
    let logs = LOGS.lock().unwrap().clone();
    assert!(logs.contains("net: GET"), "logging works: {logs}");
    for text in [&logs, &debug, &err] {
        for secret in ["bearer-secret", "apikey-secret", "share-secret", "c00kie-secret"] {
            assert!(!text.contains(secret), "{secret} leaked into {text}");
        }
    }
}

#[test]
fn a_truncated_download_is_never_renamed_into_place() {
    let dir = tempdir("dl-short");
    let dest = dir.join("short.bin");
    // promises 100 bytes, sends 5, closes
    let (port, _, h) = serve(1, |_| b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort".to_vec());
    let r = client().download(&format!("http://127.0.0.1:{port}/m"), &dest, DownloadOptions::default());
    h.join().unwrap();
    assert!(r.is_err(), "{r:?}");
    assert!(!dest.exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_download_stops_at_its_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let Ok((mut s, _)) = listener.accept() else { return };
        let _ = read_req(&mut s);
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\n\r\n");
        // one byte every 20 ms: never stalls, takes far longer than the deadline
        for _ in 0..100_000 {
            if s.write_all(b"x").is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    let dir = tempdir("dl-deadline");
    let dest = dir.join("slow.bin");
    let start = std::time::Instant::now();
    let opts = DownloadOptions { deadline: Some(Duration::from_millis(150)), ..Default::default() };
    let r = client().download(&format!("http://127.0.0.1:{port}/m"), &dest, opts);
    assert!(matches!(r, Err(NetError::Io(_))), "{r:?}");
    assert!(start.elapsed() < Duration::from_secs(4));
    assert!(!dest.exists());
    drop(h);
    let _ = std::fs::remove_dir_all(dir);
}

/// A body with no length (chunked here; close-framed the same) is stopped by the download's own cap as it arrives:
/// the up-front check has no length to compare, so this is what keeps a hostile or broken server from filling the disk.
#[test]
fn a_download_without_a_length_stops_at_its_cap() {
    let dir = tempdir("dl-chunked-cap");
    let dest = dir.join("big.bin");
    let (port, _, h) = serve(1, |_| {
        let mut out = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        for _ in 0..5 {
            out.extend_from_slice(b"3e8\r\n");
            out.extend_from_slice(&[7u8; 1000]);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"0\r\n\r\n");
        out
    });
    let opts = DownloadOptions { max_size: 1000, ..Default::default() };
    let r = client().download(&format!("http://127.0.0.1:{port}/m"), &dest, opts);
    h.join().unwrap();
    assert_eq!(r.unwrap_err(), NetError::TooLarge(1000));
    assert!(!dest.exists() && !dir.join("big.bin.part").exists(), "nothing is kept");
    // exactly at the cap is whole
    let (port, _, h) = serve(1, |_| b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nabcd\r\n0\r\n\r\n".to_vec());
    let opts = DownloadOptions { max_size: 4, ..Default::default() };
    assert_eq!(client().download(&format!("http://127.0.0.1:{port}/m"), &dest, opts).unwrap().bytes, 4);
    h.join().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

/// A stated size never lifts the cap: with both, the smaller one stops the download.
#[test]
fn a_stated_size_above_the_cap_is_refused() {
    let dir = tempdir("dl-size-over-cap");
    let dest = dir.join("big.bin");
    let (port, _, h) = serve(1, |_| response("200 OK", &[], &[1u8; 5000]));
    let opts = DownloadOptions { size: Some(5000), max_size: 1000, ..Default::default() };
    let r = client().download(&format!("http://127.0.0.1:{port}/m"), &dest, opts);
    h.join().unwrap();
    assert_eq!(r.unwrap_err(), NetError::TooLarge(1000));
    assert!(!dest.exists() && !dir.join("big.bin.part").exists());
    // a size at or under the cap is the cap
    for (size, max) in [(5000, 5000), (5000, 0), (5000, 9000)] {
        let (port, _, h) = serve(1, |_| response("200 OK", &[], &[1u8; 5000]));
        let opts = DownloadOptions { size: Some(size), max_size: max, ..Default::default() };
        assert_eq!(client().download(&format!("http://127.0.0.1:{port}/m"), &dest, opts).unwrap().bytes, 5000, "size {size}, cap {max}");
        h.join().unwrap();
        std::fs::remove_file(&dest).unwrap();
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A download that runs out of disk space deletes its `.part` (keeping it would hold the space the next try needs);
/// another write failure keeps it for that try to resume.
#[test]
fn a_full_disk_deletes_the_part_file() {
    use crate::download::FAIL_PART_WRITES;
    let dir = tempdir("dl-full");
    let dest = dir.join("big.bin");
    for (kind, kept) in [(std::io::ErrorKind::StorageFull, false), (std::io::ErrorKind::QuotaExceeded, false), (std::io::ErrorKind::Other, true)] {
        let (port, _, h) = serve(1, |_| response("200 OK", &[], &[1u8; 5000]));
        FAIL_PART_WRITES.with(|f| f.set(Some(kind)));
        let r = client().download(&format!("http://127.0.0.1:{port}/m"), &dest, DownloadOptions::default());
        FAIL_PART_WRITES.with(|f| f.set(None));
        h.join().unwrap();
        assert!(matches!(r, Err(NetError::Io(_))), "{kind:?}: {r:?}");
        assert!(!dest.exists());
        assert_eq!(dir.join("big.bin.part").exists(), kept, "{kind:?}");
        let _ = std::fs::remove_file(dir.join("big.bin.part"));
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A server that reads the upload slowly (a slow uplink: the client's sends wait longer than one
/// cancel tick) still gets every byte intact. On Windows a socket send that times out may already
/// have sent part of its data, so sending it again corrupted the TLS record stream (the server
/// answered "received fatal alert: BadRecordMac"); moved here from `lcc-fetch`, which found it.
#[test]
fn a_slow_reading_server_gets_the_whole_upload_over_tls() {
    let config = tls_server_config();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let server = std::thread::spawn(move || -> Result<String, String> {
        let (mut sock, _) = l.accept().unwrap();
        let mut conn = rustls::ServerConnection::new(config).unwrap();
        let mut plain = Vec::new();
        let mut buf = [0u8; 4096];
        let mut want: Option<usize> = None;
        let mut reads = 0u32;
        let end = |p: &[u8]| p.windows(4).position(|w| w == b"\r\n\r\n");
        loop {
            if conn.wants_write() {
                conn.write_tls(&mut sock).map_err(|e| e.to_string())?;
                continue;
            }
            let n = conn.read_tls(&mut sock).map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("client closed".into());
            }
            // read in bites with pauses: the client's send buffer fills and its sends wait
            reads += 1;
            if reads.is_multiple_of(48) {
                std::thread::sleep(Duration::from_millis(50));
            }
            conn.process_new_packets().map_err(|e| format!("server: {e}"))?;
            while let Ok(k) = conn.reader().read(&mut buf) {
                if k == 0 {
                    break;
                }
                plain.extend_from_slice(&buf[..k]);
            }
            if want.is_none()
                && let Some(i) = end(&plain)
            {
                let head = String::from_utf8_lossy(&plain[..i]).to_string();
                let len: usize = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")).unwrap().trim().parse().unwrap();
                want = Some(i + 4 + len);
            }
            if want.is_some_and(|w| plain.len() >= w) {
                break;
            }
        }
        let body = &plain[end(&plain).unwrap() + 4..];
        let sum: u64 = body.iter().enumerate().map(|(i, b)| (i as u64 % 251) * u64::from(*b)).sum();
        let reply = format!("{{\"len\":{},\"sum\":{sum}}}", body.len());
        let mut tls = rustls::StreamOwned::new(conn, sock);
        write!(tls, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
        tls.conn.send_close_notify();
        tls.flush().unwrap();
        Ok(reply)
    });
    let trust = Trust::new().with_pinned(Fingerprint::of(&b64(LEAF_B64)));
    let client = Client::new(ClientConfig { trust, stall_timeout: Duration::from_secs(30), ..ClientConfig::default() }).unwrap();
    let body: Vec<u8> = (0..12_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    let sum: u64 = body.iter().enumerate().map(|(i, b)| (i as u64 % 251) * u64::from(*b)).sum();
    let r = client.post(&format!("https://localhost:{port}/v1/erase")).body("application/json", body).send();
    let served = server.join().unwrap();
    assert_eq!(served, Ok(format!("{{\"len\":12000000,\"sum\":{sum}}}")));
    let r = r.unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.text().unwrap(), served.unwrap());
}

/// A server whose TLS layer can't read what arrived answers with a fatal alert: that is reported
/// as the server closing the secure connection (BadRecordMac), and as a request it never acted
/// on, so sending it again is safe. A failure after the request went out is not.
#[test]
fn a_server_alert_means_the_request_was_not_delivered() {
    let config = tls_server_config();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut sock, _) = l.accept().unwrap();
        let mut conn = rustls::ServerConnection::new(config).unwrap();
        let mut seen = 0usize;
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            while conn.wants_write() {
                conn.write_tls(&mut sock).unwrap();
            }
            let n = sock.read(&mut buf).unwrap();
            if n == 0 {
                return;
            }
            // a byte damaged on the way, well after the handshake
            if !conn.is_handshaking() && seen + n > 40_000 && seen <= 40_000 {
                let i = 40_000 - seen;
                buf[i.min(n - 1)] ^= 0x5a;
            }
            seen += n;
            conn.read_tls(&mut &buf[..n]).unwrap();
            if conn.process_new_packets().is_err() {
                // the alert goes out, then the server stops sending and drains what still arrives
                let _ = conn.write_tls(&mut sock);
                let _ = sock.shutdown(std::net::Shutdown::Write);
                sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                while sock.read(&mut buf).is_ok_and(|n| n > 0) {}
                return;
            }
            let mut sink = [0u8; 16 * 1024];
            while let Ok(k) = conn.reader().read(&mut sink) {
                if k == 0 {
                    break;
                }
            }
        }
    });
    let trust = Trust::new().with_pinned(Fingerprint::of(&b64(LEAF_B64)));
    let client = Client::new(ClientConfig { trust, stall_timeout: Duration::from_secs(10), ..ClientConfig::default() }).unwrap();
    let r = client.post(&format!("https://localhost:{port}/v1/erase")).body("application/octet-stream", vec![b'x'; 400_000]).send_staged();
    let Err((e, stage)) = r else { panic!("the server refused it") };
    server.join().unwrap();
    assert!(matches!(&e, NetError::TlsAlert(a) if a.contains("BadRecordMac")), "{e:?} at {stage:?}");
    assert_eq!(e.to_string(), "the server closed the secure connection (BadRecordMac)");
    assert!(not_delivered(&e, stage) && transient(&e));
    // a connection that broke after the request was sent may have been acted on
    assert!(!not_delivered(&NetError::Io("connection reset".into()), Stage::Receive));
    assert!(not_delivered(&NetError::Io("connection reset".into()), Stage::Send));
    assert!(not_delivered(&NetError::Connect("refused".into()), Stage::Connect));
    assert!(!transient(&NetError::Cancelled) && !not_delivered(&NetError::Cancelled, Stage::Connect));
}

/// A failure before anything went out is at the connect stage; one after the request was sent, at
/// the receive stage (where a POST may already have been acted on).
#[test]
fn send_staged_says_how_far_a_failure_got() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let c = client();
    let (e, stage) = c.post(&format!("http://127.0.0.1:{port}/")).body("text/plain", b"x".to_vec()).send_staged().unwrap_err();
    assert!(matches!(e, NetError::Connect(_)) && stage == Stage::Connect, "{e:?} {stage:?}");
    let (_, stage) = c.get("ftp://x/").send_staged().unwrap_err();
    assert_eq!(stage, Stage::Connect);
    // the server reads the request and closes without answering
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let (s, _) = l.accept().unwrap();
        let _ = read_req(&s);
    });
    let (e, stage) = c.post(&format!("http://127.0.0.1:{port}/")).body("text/plain", b"x".to_vec()).send_staged().unwrap_err();
    h.join().unwrap();
    assert_eq!(stage, Stage::Receive, "{e:?}");
    assert!(!not_delivered(&e, stage));
}

/// A borrowed flag reaches a request in flight: a stalled server is left at once on Cancel, well
/// before the stall timeout.
#[test]
fn with_cancel_follows_a_borrowed_flag() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let _h = std::thread::spawn(move || {
        let (s, _) = l.accept().unwrap();
        let _ = read_req(&s);
        std::thread::sleep(Duration::from_secs(5));
    });
    let c = Client::new(ClientConfig { stall_timeout: Duration::from_secs(20), ..ClientConfig::default() }).unwrap();
    let flag = AtomicBool::new(false);
    let started = std::time::Instant::now();
    let r = std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(true, Ordering::Relaxed);
        });
        with_cancel(&flag, |c2| c.get(&format!("http://127.0.0.1:{port}/")).cancel(c2).send().map(|r| r.status))
    });
    assert_eq!(r, Err(NetError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    // a flag already up cancels before connecting; the helper ends with the call
    let up = AtomicBool::new(true);
    assert_eq!(with_cancel(&up, |c2| c.get("http://127.0.0.1:9/").cancel(c2).send().map(|r| r.status)), Err(NetError::Cancelled));
    assert_eq!(with_cancel(&AtomicBool::new(false), |_| 7), 7);
}

#[test]
fn display_leaves_out_the_query() {
    let u = Url::parse("https://Models.Example:8443/a/b.onnx?token=secret").unwrap();
    assert_eq!(u.display(), "https://models.example:8443/a/b.onnx");
}

#[test]
fn abort_unsent_breaks_off_an_upload_but_not_the_wait_for_its_reply() {
    // the server takes the connection and reads nothing: the upload cannot finish
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (release, done) = std::sync::mpsc::channel::<()>();
    let h = std::thread::spawn(move || {
        let held = listener.accept();
        let _ = done.recv();
        drop(held);
    });
    let c = Client::new(ClientConfig { stall_timeout: Duration::from_secs(60), ..ClientConfig::default() }).unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let f2 = flag.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        f2.store(true, Ordering::Relaxed);
    });
    let url = format!("http://127.0.0.1:{port}/");
    let failed = c.post(&url).body("application/octet-stream", vec![7; 32 << 20]).abort_unsent(flag).send_staged();
    assert_eq!(failed.err(), Some((NetError::Cancelled, Stage::Send)));
    drop(release);
    h.join().unwrap();

    // raised once the whole request has arrived: the reply is still read
    let flag = Arc::new(AtomicBool::new(false));
    let f2 = flag.clone();
    let (port, _, h) = serve(1, move |_| {
        f2.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(100));
        response("200 OK", &[], b"made")
    });
    let url = format!("http://127.0.0.1:{port}/");
    assert_eq!(client().post(&url).body("application/octet-stream", vec![7; 1024]).abort_unsent(flag).send().unwrap().text().unwrap(), "made");
    h.join().unwrap();
}
