//! `http.request` with the `httpFiles` host feature, against in-process servers on 127.0.0.1 (no
//! external network): files streamed up and down, multipart forms, binary answers and response
//! headers, the per-request timeout, server certificates the user trusts, and the call's budget
//! and cancel around a transfer. Hostile requests fail before anything is sent or written.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::Engine;
use lcc_plugins::{Begun, Error, Group, Limits, Manager, NoHost, Permissions, Request};
use serde_json::{Value, json};

const ID: &str = "test.http";

/// A module whose command sends each of `requests` in turn, logging each reply (its
/// `{"ok"|"error"}` envelope), and answers with the last reply.
fn module(manifest: &str, requests: &[Value]) -> Vec<u8> {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let texts: Vec<String> = requests.iter().map(Value::to_string).collect();
    assert!(texts.iter().all(|t| t.len() < 4096) && texts.len() < 24, "requests must fit their slots");
    let data: String = texts.iter().enumerate().map(|(k, t)| format!("(data (i32.const {}) \"{}\")\n", 8192 + 4096 * k, esc(t))).collect();
    let mut body: String = texts
        .iter()
        .enumerate()
        .map(|(k, t)| {
            format!(
                "(local.set $n (call $call (i32.const {}) (i32.const {})))
                 (call $response (i32.const 262144))
                 (call $log (i32.const 262144) (local.get $n))\n",
                8192 + 4096 * k,
                t.len()
            )
        })
        .collect();
    body.push_str("(i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 262144))");
    let src = format!(
        r#"(module
  (import "host" "call" (func $call (param i32 i32) (result i32)))
  (import "host" "response" (func $response (param i32)))
  (import "host" "log" (func $log (param i32 i32)))
  {data}
  (memory (export "memory") 40)
  (data (i32.const 16) "{m}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64)
    (i64.or (i64.shl (i64.const {mlen}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param $n i32) (result i32) (local $old i32)
    (local.set $old (memory.grow (i32.shr_u (i32.add (local.get $n) (i32.const 65535)) (i32.const 16))))
    (if (result i32) (i32.eq (local.get $old) (i32.const -1))
      (then (i32.const 0)) (else (i32.mul (local.get $old) (i32.const 65536)))))
  (func (export "lcc_handle") (param $ptr i32) (param $len i32) (result i64) (local $n i32)
    {body})
)"#,
        m = esc(manifest),
        mlen = manifest.len()
    );
    wat::parse_str(&src).unwrap_or_else(|e| panic!("bad test WAT: {e}\n{src}"))
}

/// A plug-in asking for `httpFiles`, host 127.0.0.1 and folder `root` (writable); its command is a
/// job when `job`.
fn manifest(root: &Path, job: bool) -> String {
    json!({"id": ID, "name": "HTTP", "version": "1.0.0", "requires": ["httpFiles", "jobs"],
        "permissions": {"network": ["127.0.0.1"], "fs": [{"path": root, "write": true}]},
        "commands": [{"id": "go", "label": "Go", "job": job}]})
    .to_string()
}

fn grant(root: &Path) -> Permissions {
    Permissions {
        network: vec!["127.0.0.1".into()],
        fs: vec![lcc_plugins::FsRoot { path: root.display().to_string(), write: true }],
        ..Default::default()
    }
}

fn folder(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lcc-plugins-http-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

fn at(root: &Path, rest: &str) -> String {
    root.join(rest).display().to_string()
}

/// The replies the plug-in logged, in order.
fn replies(m: &Manager) -> Vec<Value> {
    m.get(ID).unwrap().log.iter().filter_map(|l| serde_json::from_str(&l.text).ok()).collect()
}

/// Installs `requests` as a plug-in with `root` and 127.0.0.1 granted and runs its command: each
/// reply, in order.
fn calls(root: &Path, requests: &[Value]) -> Vec<Value> {
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&module(&manifest(root, false), requests), Some(grant(root)), false).unwrap();
    let _ = m.run_command(ID, "go", &json!({}), &[], &mut NoHost);
    replies(&m)
}

#[derive(Debug, Clone)]
struct Req {
    method: String,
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
    let method = line.split_whitespace().next()?.to_string();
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
    Some(Req { method, headers, body })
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

type Seen = Arc<Mutex<Vec<Req>>>;

/// Serves connections with `handler` until the test ends; the requests seen are collected.
fn serve(handler: impl Fn(&Req, &mut std::net::TcpStream) + Send + 'static) -> (u16, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Seen = Arc::default();
    let seen2 = seen.clone();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let Ok(mut s) = s else { return };
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let Some(req) = read_req(&mut s) else { continue };
            seen2.lock().unwrap().push(req.clone());
            handler(&req, &mut s);
        }
    });
    (port, seen)
}

/// Files go up from disk (`bodyFile`, `multipart` file parts) and down to disk (`saveTo`); binary
/// answers come back as base64 and every answer brings its headers.
#[test]
fn files_go_up_and_down_and_answers_keep_their_bytes_and_headers() {
    let root = folder("files");
    let raw: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(root.join("photo.raw"), &raw).unwrap();
    std::fs::create_dir_all(root.join("down")).unwrap();
    let binary: Vec<u8> = (0..=255u8).collect();
    let served = raw.clone();
    let (port, seen) = serve(move |req, s| {
        let reply = match req.method.as_str() {
            // an upload: its size and type back
            "PUT" | "POST" => response("201 Created", &[("X-Seen", "a"), ("x-seen", "b")], format!("{}", req.body.len()).as_bytes()),
            _ if req.header("x-want") == Some("binary") => response("200 OK", &[("Content-Type", "application/octet-stream")], &binary),
            _ if req.header("x-want") == Some("missing") => response("404 Not Found", &[], b"no such file"),
            _ => response("200 OK", &[("Content-Type", "image/x-raw")], &served),
        };
        let _ = s.write_all(&reply);
    });
    let url = format!("http://127.0.0.1:{port}/up");
    let r = calls(
        &root,
        &[
            json!({"method": "http.request", "params": {"method": "PUT", "url": url, "bodyFile": at(&root, "photo.raw"), "contentType": "image/x-raw"}}),
            json!({"method": "http.request", "params": {"method": "POST", "url": url, "multipart": [
                {"name": "meta", "text": "{\"a\":1}"},
                {"name": "asset", "file": at(&root, "photo.raw"), "contentType": "image/x-raw"},
                {"name": "thumb", "base64": "AAEC", "filename": "t.bin"}]}}),
            json!({"method": "http.request", "params": {"url": url, "saveTo": at(&root, "down/photo.raw")}}),
            json!({"method": "http.request", "params": {"url": url, "headers": {"X-Want": "binary"}, "responseBase64": true}}),
            // an error status: nothing saved, the server's answer inline
            json!({"method": "http.request", "params": {"url": url, "headers": {"X-Want": "missing"}, "saveTo": at(&root, "down/missing.raw")}}),
            json!({"method": "http.request", "params": {"url": url, "timeout": 2.5, "saveTo": at(&root, "down/photo.raw"), "overwrite": true}}),
        ],
    );
    assert_eq!(r.len(), 6, "{r:?}");
    let up = &r[0]["ok"];
    assert_eq!(up["status"], 201, "{r:?}");
    assert_eq!(up["body"], "300000");
    assert_eq!(up["headers"]["x-seen"], "a, b", "repeated headers joined, names in lower case");
    let form = &r[1]["ok"];
    assert_eq!(form["status"], 201, "{r:?}");
    let down = &r[2]["ok"];
    assert_eq!(down["status"], 200, "{r:?}");
    assert_eq!(down["size"], 300_000);
    assert!(down.get("body").is_none(), "a saved answer isn't sent back too");
    assert_eq!(std::fs::read(root.join("down/photo.raw")).unwrap(), raw);
    let bin = &r[3]["ok"];
    assert_eq!(base64::engine::general_purpose::STANDARD.decode(bin["bodyBase64"].as_str().unwrap()).unwrap(), (0..=255u8).collect::<Vec<_>>());
    assert_eq!(bin["contentType"], "application/octet-stream");
    let missing = &r[4]["ok"];
    assert_eq!(missing["status"], 404);
    assert_eq!(missing["body"], "no such file");
    assert!(missing.get("saved").is_some_and(Value::is_null), "{missing}");
    assert!(!root.join("down/missing.raw").exists(), "an error answer is never saved");
    assert_eq!(r[5]["ok"]["size"], 300_000, "{r:?}");
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].body, raw, "the file went up whole");
    assert_eq!(seen[0].header("content-type"), Some("image/x-raw"));
    let body = String::from_utf8_lossy(&seen[1].body);
    assert!(seen[1].header("content-type").unwrap().starts_with("multipart/form-data; boundary="));
    assert!(body.contains("name=\"meta\"") && body.contains("{\"a\":1}"));
    assert!(body.contains("name=\"asset\"; filename=\"photo.raw\"") && body.contains("name=\"thumb\"; filename=\"t.bin\""));
    let _ = std::fs::remove_dir_all(&root);
}

/// Hostile requests fail, each with an error, before anything is sent or written.
#[test]
fn hostile_http_requests_fail_before_anything_is_sent() {
    let root = folder("hostile");
    std::fs::write(root.join("in.bin"), b"abc").unwrap();
    std::fs::write(root.join("there.bin"), b"keep").unwrap();
    let outside = std::env::temp_dir().join(format!("lcc-plugins-http-outside-{}.bin", std::process::id()));
    std::fs::write(&outside, b"secret").unwrap();
    let (port, seen) = serve(|_, s| {
        let _ = s.write_all(&response("200 OK", &[], b"ok"));
    });
    let url = format!("http://127.0.0.1:{port}/x");
    let many: Vec<Value> = (0..65).map(|i| json!({"name": format!("p{i}"), "text": "x"})).collect();
    let cases: Vec<(Value, &str)> = vec![
        (json!({"url": url, "bodyFile": outside.display().to_string()}), "not inside a folder"),
        (json!({"url": url, "bodyFile": at(&root, "missing.bin")}), "missing.bin"),
        (json!({"url": url, "bodyFile": root.display().to_string()}), ""),
        (json!({"url": url, "bodyFile": 7}), "`bodyFile` must be a path"),
        (json!({"url": url, "bodyFile": "relative.bin"}), "absolute"),
        (json!({"url": url, "saveTo": outside.display().to_string(), "overwrite": true}), "not inside a folder"),
        (json!({"url": url, "saveTo": at(&root, "there.bin")}), "already there"),
        (json!({"url": url, "saveTo": at(&root, "no/such/folder.bin")}), "folder doesn't exist"),
        (json!({"url": url, "saveTo": root.display().to_string(), "overwrite": true}), ""),
        (json!({"url": url, "saveTo": format!("{}/../escape.bin", root.display())}), ""),
        (json!({"url": url, "saveTo": false}), "must be a path"),
        (json!({"url": url, "overwrite": "yes"}), "true or false"),
        (json!({"url": url, "responseBase64": 1}), "true or false"),
        (json!({"url": url, "body": "a", "bodyFile": at(&root, "in.bin")}), "give one of"),
        (json!({"url": url, "body": 5}), "`body` must be text"),
        (json!({"url": url, "contentType": 5, "body": "x"}), "`contentType`"),
        (json!({"url": url, "contentType": "a\r\nb", "bodyFile": at(&root, "in.bin")}), "header"),
        (json!({"url": url, "timeout": -1}), "`timeout`"),
        (json!({"url": url, "timeout": 0}), "`timeout`"),
        (json!({"url": url, "timeout": 1e12}), "`timeout`"),
        (json!({"url": url, "timeout": "soon"}), "`timeout`"),
        (json!({"url": url, "multipart": "x"}), "`multipart`"),
        (json!({"url": url, "multipart": [{"text": "no name"}]}), "`multipart`"),
        (json!({"url": url, "multipart": [{"name": "a"}]}), "`multipart`"),
        (json!({"url": url, "multipart": [{"name": "a", "text": 1}]}), "`multipart`"),
        (json!({"url": url, "multipart": [{"name": "x".repeat(300), "text": "a"}]}), "at most"),
        (json!({"url": url, "multipart": [{"name": "a", "file": outside.display().to_string()}]}), "not inside a folder"),
        (json!({"url": url, "multipart": [{"name": "a", "base64": "!!"}]}), ""),
        (json!({"url": url, "multipart": many}), "at most 64"),
        (json!({"url": url, "method": "TRACE"}), "unsupported"),
        (json!({"url": "ftp://127.0.0.1/x"}), ""),
    ];
    let requests: Vec<Value> = cases.iter().map(|(p, _)| json!({"method": "http.request", "params": p})).collect();
    for (chunk, cases) in requests.chunks(20).zip(cases.chunks(20)) {
        let r = calls(&root, chunk);
        assert_eq!(r.len(), cases.len(), "{r:?}");
        for (reply, (params, needle)) in r.iter().zip(cases) {
            let e = reply["error"].as_str().unwrap_or_else(|| panic!("{params}: it worked: {reply}"));
            assert!(e.contains(needle), "{params}: {e}");
        }
    }
    assert!(seen.lock().unwrap().is_empty(), "nothing reached the server");
    assert_eq!(std::fs::read(root.join("there.bin")).unwrap(), b"keep");
    assert_eq!(std::fs::read(&outside).unwrap(), b"secret");
    let mut names: Vec<String> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, ["in.bin", "there.bin"], "nothing written, no temp file left");
    let _ = (std::fs::remove_dir_all(&root), std::fs::remove_file(&outside));
}

/// A server that never answers stops the request at its `timeout`, not the default 30 s.
#[test]
fn the_timeout_bounds_a_silent_server() {
    let root = folder("timeout");
    let (port, _) = serve(|_, s| {
        std::thread::sleep(Duration::from_secs(8));
        let _ = s.write_all(&response("200 OK", &[], b"late"));
    });
    let t = Instant::now();
    let r = calls(&root, &[json!({"method": "http.request", "params": {"url": format!("http://127.0.0.1:{port}/"), "timeout": 0.5}})]);
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    assert!(r[0]["error"].as_str().unwrap().contains("stopped responding"), "{r:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A prepare step reads only: saving an answer to a file is a write.
#[test]
fn a_request_that_saves_is_a_write() {
    let root = folder("prepare");
    let manifest = json!({"id": ID, "name": "HTTP", "version": "1.0.0", "requires": ["httpFiles"],
        "permissions": {"network": ["127.0.0.1"], "fs": [{"path": root, "write": true}]},
        "commands": [{"id": "go", "label": "Go", "prepare": true}]})
    .to_string();
    let req = json!({"method": "http.request", "params": {"url": "http://127.0.0.1:9/", "saveTo": at(&root, "x.bin")}});
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&module(&manifest, &[req]), Some(grant(&root)), false).unwrap();
    let _ = m.prepare_command(ID, "go", &[], &mut NoHost);
    let r = replies(&m);
    assert!(r[0]["error"].as_str().unwrap().contains("can only read"), "{r:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Cancels once it has seen `after` byte reports.
struct CancelAfter {
    after: u64,
    seen: std::cell::Cell<u64>,
}

impl lcc_plugins::JobReporter for CancelAfter {
    fn progress(&self, _: u64, _: u64, unit: lcc_plugins::JobUnit) {
        assert_eq!(unit, lcc_plugins::JobUnit::Bytes);
        self.seen.set(self.seen.get() + 1);
    }
    fn detail(&self, _: &str) {}
    fn item_done(&self) {}
    fn item_failed(&self, _: &str) {}
    fn cancelled(&self) -> bool {
        self.seen.get() >= self.after
    }
}

/// A server that sends `chunks` pieces of 64 KiB, `gap` apart.
fn slow_server(chunks: usize, gap: Duration) -> u16 {
    serve(move |_, s| {
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", chunks * 65536);
        if s.write_all(head.as_bytes()).is_err() {
            return;
        }
        for _ in 0..chunks {
            std::thread::sleep(gap);
            if s.write_all(&[7u8; 65536]).is_err() {
                return;
            }
        }
    })
    .0
}

fn run_job(m: &mut Manager, rep: &CancelAfter) -> lcc_plugins::Result<Value> {
    let Begun::Call(mut call) = m.begin_command(ID, "go", &json!({}), &[], &Value::Null, &mut NoHost).unwrap() else { panic!("no prepare step") };
    let outcome = call.run_with(&mut NoHost, rep);
    m.end(*call, Some(outcome))
}

/// In a job a transfer's time is outside the call's wall-clock budget and its bytes show on the
/// row; a cancel stops it within a moment, and nothing is left at `saveTo`.
#[test]
fn a_transfer_in_a_job_is_outside_the_budget_and_stops_on_cancel() {
    let root = folder("job");
    let port = slow_server(6, Duration::from_millis(80));
    let req = json!({"method": "http.request", "params": {"url": format!("http://127.0.0.1:{port}/"), "saveTo": at(&root, "big.bin")}});
    let mut m = Manager::in_memory();
    m.set_limits(Limits { wall_time_ms: 150, ..Limits::default() });
    m.install_bytes_by_user(&module(&manifest(&root, true), &[req]), Some(grant(&root)), false).unwrap();
    let rep = CancelAfter { after: u64::MAX, seen: Default::default() };
    let r = run_job(&mut m, &rep).unwrap();
    assert_eq!(r["size"], 6 * 65536, "{r}");
    assert!(rep.seen.get() > 0, "bytes reported to the row");
    std::fs::remove_file(root.join("big.bin")).unwrap();

    // cancelled after the first report
    let port = slow_server(100, Duration::from_millis(50));
    let req = json!({"method": "http.request", "params": {"url": format!("http://127.0.0.1:{port}/"), "saveTo": at(&root, "big.bin")}});
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&module(&manifest(&root, true), &[req]), Some(grant(&root)), false).unwrap();
    let rep = CancelAfter { after: 1, seen: Default::default() };
    let t = Instant::now();
    let r = run_job(&mut m, &rep);
    assert!(t.elapsed() < Duration::from_secs(3), "the cancel stopped it: {:?}", t.elapsed());
    assert_eq!(r.unwrap_err(), Error::Cancelled);
    let names: Vec<_> = std::fs::read_dir(&root).unwrap().collect();
    assert!(names.is_empty(), "nothing left at saveTo, no temp file");
    let _ = std::fs::remove_dir_all(&root);
}

/// Outside a job a transfer counts against the budget and stops when it runs out.
#[test]
fn a_transfer_outside_a_job_stops_at_the_budget() {
    let root = folder("budget");
    let port = slow_server(100, Duration::from_millis(50));
    let req = json!({"method": "http.request", "params": {"url": format!("http://127.0.0.1:{port}/"), "saveTo": at(&root, "big.bin")}});
    let mut m = Manager::in_memory();
    m.set_limits(Limits { wall_time_ms: 300, ..Limits::default() });
    m.install_bytes_by_user(&module(&manifest(&root, false), &[req]), Some(grant(&root)), false).unwrap();
    let t = Instant::now();
    let r = m.run_command(ID, "go", &json!({}), &[], &mut NoHost);
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    // the call fails at its budget (the transfer stopped with it)
    assert!(r.is_err(), "{r:?}");
    assert!(std::fs::read_dir(&root).unwrap().next().is_none(), "nothing left at saveTo");
    let _ = std::fs::remove_dir_all(&root);
}

// A test CA and a leaf for `localhost` / 127.0.0.1 it signed, as `lcc-net`'s tests use them.
const LEAF_B64: &str = "MIIBqTCCAU6gAwIBAgIUHPx6OQjNVD01xDDk464Uj1xwmzcwCgYIKoZIzj0EAwIwEjEQMA4GA1UEAwwHVGVzdCBDQTAgFw0yNjEwMTAwMDA1NDlaGA8yMTI2MDkxNjAwMDU0OVowFDESMBAGA1UEAwwJbG9jYWxob3N0MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEFPSyEHSnzWNFWHjo6Fsccp8IUISLOIv2JcW4dwim6VlrvmcgH4fSRtMLq9JDbrs7eGp5J/7qj5VL3iqt4kGTI6N+MHwwGgYDVR0RBBMwEYIJbG9jYWxob3N0hwR/AAABMAkGA1UdEwQCMAAwEwYDVR0lBAwwCgYIKwYBBQUHAwEwHQYDVR0OBBYEFIkl10ciEZxIBMwplQXH2M/FHL6EMB8GA1UdIwQYMBaAFKqM68Y6JJb+RsT9hW35DdCWbtsTMAoGCCqGSM49BAMCA0kAMEYCIQCGcYFLw3UXrn8ea/Hfn4plLzgTQLoQzYhaA86WzbiexQIhAM/ozbpH7BFWxXjrbJfUwlFZ5A6k670RBOEwjjudfnO4";
const KEY_B64: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgP7on22FsY1CzXydImw0X41brmtJ52CZx4n9+5T6HDV+hRANCAAQU9LIQdKfNY0VYeOjoWxxynwhQhIs4i/Ylxbh3CKbpWWu+ZyAfh9JG0wur0kNuuzt4ankn/uqPlUveKq3iQZMj";

fn b64(s: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(s).unwrap()
}

/// An HTTPS server with the test leaf certificate (no public authority vouches for it), answering
/// "secure" to every connection until the test ends.
fn tls_serve() -> (u16, JoinHandle<()>) {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let config = Arc::new(
        rustls::ServerConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![CertificateDer::from(b64(LEAF_B64))], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(b64(KEY_B64))))
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        for s in listener.incoming() {
            let Ok(s) = s else { return };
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

/// The SHA-256 fingerprint of the test leaf, as the host shows it.
fn leaf_fingerprint() -> String {
    use sha2::Digest;
    sha2::Sha256::digest(b64(LEAF_B64)).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

fn run_asking(m: &mut Manager) -> (lcc_plugins::Result<Value>, Vec<Request>) {
    let Begun::Call(mut call) = m.begin_command(ID, "go", &json!({}), &[], &Value::Null, &mut NoHost).unwrap() else { panic!("no call") };
    call.ask_user();
    let outcome = call.run(&mut NoHost);
    let needs = call.take_needs();
    (m.end(*call, Some(outcome)), needs)
}

/// A server certificate no public authority vouches for: the request fails naming its
/// fingerprint; with the user there it is asked about, and once trusted (per plug-in and host) the
/// request goes through; with nobody to ask it fails saying how the user gets asked; denied, it
/// fails without asking; revoked, it is asked about again.
#[test]
fn a_certificate_the_user_trusts_is_reached_and_one_they_dont_isnt() {
    let root = folder("tls");
    let (port, _h) = tls_serve();
    let fp = leaf_fingerprint();
    let req = json!({"method": "http.request", "params": {"url": format!("https://127.0.0.1:{port}/")}});
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&module(&manifest(&root, false), &[req]), Some(grant(&root)), false).unwrap();

    // nobody to ask
    let e = m.run_command(ID, "go", &json!({}), &[], &mut NoHost).unwrap_err().to_string();
    assert!(e.contains(&fp) && e.contains("asked when a command"), "{e}");

    // asked: the call names what it needs
    let (r, needs) = run_asking(&mut m);
    let e = r.unwrap_err().to_string();
    assert!(e.contains(&fp), "{e}");
    let need = Request::value(Group::Certificate, format!("127.0.0.1 {fp}"));
    assert_eq!(needs, vec![need.clone()]);

    // trusted: it goes through, and the trust is listed
    m.allow_by_user(ID, &need).unwrap();
    let (r, needs) = run_asking(&mut m);
    assert!(needs.is_empty());
    assert_eq!(r.unwrap()["body"], "secure");
    let listed = m.get(ID).unwrap().requests();
    assert!(listed.iter().any(|r| r["group"] == "certificate" && r["fingerprint"] == fp && r["host"] == "127.0.0.1"), "{listed:?}");

    // revoked: asked about again
    m.revoke(ID, &need).unwrap();
    let (r, needs) = run_asking(&mut m);
    assert!(r.is_err());
    assert_eq!(needs, vec![need.clone()]);

    // denied: refused quietly
    m.deny_by_user(ID, &need, "2026-12-02").unwrap();
    let (r, needs) = run_asking(&mut m);
    assert!(r.unwrap_err().to_string().contains("not granted"));
    assert!(needs.is_empty());

    // a certificate for a host the manifest doesn't reach can't be allowed, nor one that isn't one
    assert!(m.allow_by_user(ID, &Request::value(Group::Certificate, format!("example.org {fp}"))).is_err());
    assert!(m.allow_by_user(ID, &Request::value(Group::Certificate, "127.0.0.1 nope")).is_err());
    assert!(m.allow_by_user(ID, &Request::group(Group::Certificate)).is_err());
    // nor can a command add one
    let mut with = grant(&root);
    with.certificates.push(format!("127.0.0.1 {fp}"));
    assert!(m.set_grant(ID, with).is_err(), "only the user trusts a certificate");
    let _ = std::fs::remove_dir_all(&root);
}
