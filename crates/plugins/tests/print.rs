//! The `print.*` host calls (host feature `print`) against a fake host whose "printers" keep what
//! they are sent: the permission, printers on the local network (or a `network` host), PDF and
//! JPEG files read from a granted folder, the printer's options, an `ipps://` certificate the user
//! trusts for the plug-in (asked about like any permission), and hostile requests failing before
//! anything is sent. The IPP client itself is tested in `lcc-print`, and the engine's host against
//! its virtual printer.

use std::path::{Path, PathBuf};

use lcc_plugins::print::{PrintFailure, PrintJob, PrintOptions, PrintTarget};
use lcc_plugins::{Begun, Group, HostApi, Manager, Permissions, Request};
use serde_json::{Value, json};

const ID: &str = "test.print";

fn fingerprint() -> String {
    "AB:".repeat(31) + "AB"
}

/// A module whose command sends each of `requests` in turn, logging each reply (its
/// `{"ok"|"error"}` envelope), and answers with the last reply.
fn module(manifest: &str, requests: &[Value]) -> Vec<u8> {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let texts: Vec<String> = requests.iter().map(Value::to_string).collect();
    assert!(texts.iter().all(|t| t.len() < 8192) && texts.len() < 24, "requests must fit their slots");
    let data: String = texts.iter().enumerate().map(|(k, t)| format!("(data (i32.const {}) \"{}\")\n", 8192 + 8192 * k, esc(t))).collect();
    let mut body: String = texts
        .iter()
        .enumerate()
        .map(|(k, t)| {
            format!(
                "(local.set $n (call $call (i32.const {}) (i32.const {})))
                 (call $response (i32.const 262144))
                 (call $log (i32.const 262144) (local.get $n))\n",
                8192 + 8192 * k,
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

/// A plug-in asking for `print`, the network host `print.example.com` and folder `root` (read).
fn manifest(root: &Path) -> String {
    json!({"id": ID, "name": "Print", "version": "1.0.0", "requires": ["print"],
        "permissions": {"print": true, "network": ["print.example.com"], "fs": [{"path": root, "write": false}]},
        "commands": [{"id": "go", "label": "Go"}]})
    .to_string()
}

fn grant(root: &Path) -> Permissions {
    Permissions {
        print: true,
        network: vec!["print.example.com".into()],
        fs: vec![lcc_plugins::FsRoot { path: root.display().to_string(), write: false }],
        ..Default::default()
    }
}

fn folder(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lcc-plugins-print-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("page.pdf"), b"%PDF-1.7\nhello").unwrap();
    std::fs::write(d.join("photo.jpg"), b"\xFF\xD8\xFF\xE0jpeg").unwrap();
    std::fs::write(d.join("notes.txt"), b"not a print").unwrap();
    d.canonicalize().unwrap()
}

fn at(root: &Path, rest: &str) -> String {
    root.join(rest).display().to_string()
}

/// A host whose printers keep every job; an `ipps://` printer on `secure.local` or `[::1]` has a
/// certificate only the plug-in's own trust lets through, and `offline.local` doesn't answer.
#[derive(Default)]
struct Fake {
    jobs: Vec<(PrintTarget, PrintJob)>,
    asked: Vec<String>,
}

impl Fake {
    fn reach(&mut self, t: &PrintTarget) -> Result<(), PrintFailure> {
        self.asked.push(t.uri.clone());
        let secure = t.uri.starts_with("ipps://secure.local") || t.uri.starts_with("ipps://[::1]");
        if secure && !t.pins.contains(&fingerprint()) {
            return Err(PrintFailure::Untrusted { fingerprint: fingerprint() });
        }
        if t.host == "offline.local" {
            return Err(PrintFailure::Failed("connection refused".into()));
        }
        Ok(())
    }
}

impl HostApi for Fake {
    fn print_printers(&mut self, server: &str) -> Result<Value, String> {
        Ok(json!([{"name": "Office", "uri": format!("ipp://{server}/printers/Office"), "info": "Laser"}]))
    }
    fn print_info(&mut self, t: &PrintTarget) -> Result<Value, PrintFailure> {
        self.reach(t)?;
        Ok(json!({"name": "Office", "state": "idle", "formats": ["application/pdf", "image/jpeg"]}))
    }
    fn print_send(&mut self, t: &PrintTarget, job: &PrintJob) -> Result<Value, PrintFailure> {
        self.reach(t)?;
        self.jobs.push((t.clone(), job.clone()));
        Ok(json!({"job": self.jobs.len(), "warnings": []}))
    }
    fn print_status(&mut self, t: &PrintTarget, job: i32) -> Result<Value, PrintFailure> {
        self.reach(t)?;
        Ok(json!({"job": job, "state": "completed", "stateCode": 9, "final": true, "reasons": [], "message": ""}))
    }
}

/// Installs a plug-in sending `requests` with `grant` and runs its command on `host`: each reply.
fn run(root: &Path, grant: Permissions, requests: &[Value], host: &mut Fake) -> Vec<Value> {
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&module(&manifest(root), requests), Some(grant), false).unwrap();
    let _ = m.run_command(ID, "go", &json!({}), &[], host);
    m.get(ID).unwrap().log.iter().filter_map(|l| serde_json::from_str(&l.text).ok()).collect()
}

fn run_asking(m: &mut Manager, host: &mut Fake) -> (lcc_plugins::Result<Value>, Vec<Request>) {
    let Begun::Call(mut call) = m.begin_command(ID, "go", &json!({}), &[], &Value::Null, host).unwrap() else { panic!("no call") };
    call.ask_user();
    let outcome = call.run(host);
    let needs = call.take_needs();
    (m.end(*call, Some(outcome)), needs)
}

/// The printers of a CUPS server, one printer's attributes, a PDF and a JPEG sent with copies,
/// a name and options, and the job's state; a printer on a `network` host too.
#[test]
fn files_are_printed_on_local_printers() {
    let root = folder("send");
    let mut host = Fake::default();
    let p = "ipp://office.local/printers/Office";
    let r = run(
        &root,
        grant(&root),
        &[
            json!({"method": "print.printers", "params": {}}),
            json!({"method": "print.printers", "params": {"server": "192.168.1.2:631"}}),
            json!({"method": "print.info", "params": {"printer": p}}),
            json!({"method": "print.send", "params": {"printer": p, "file": at(&root, "page.pdf"), "copies": 2, "name": "Contact sheet",
                "options": {"mediaType": "photographic-glossy", "printQuality": "high", "sides": "one-sided"}}}),
            json!({"method": "print.send", "params": {"printer": "ipp://192.168.1.30:631/ipp/print", "file": at(&root, "photo.jpg")}}),
            json!({"method": "print.status", "params": {"printer": p, "job": 1}}),
            json!({"method": "print.info", "params": {"printer": "ipp://print.example.com/ipp/print"}}),
            json!({"method": "print.info", "params": {"printer": "ipp://offline.local/"}}),
        ],
        &mut host,
    );
    assert_eq!(r[0]["ok"][0]["uri"], "ipp://localhost:631/printers/Office", "{r:?}");
    assert_eq!(r[1]["ok"][0]["uri"], "ipp://192.168.1.2:631/printers/Office");
    assert_eq!(r[2]["ok"]["name"], "Office");
    assert_eq!(r[3]["ok"], json!({"job": 1, "warnings": [], "format": "pdf", "copies": 2, "size": 14}));
    assert_eq!(r[4]["ok"]["format"], "jpeg");
    assert_eq!(r[4]["ok"]["copies"], 1);
    assert_eq!(r[5]["ok"]["state"], "completed");
    assert!(r[6]["ok"].is_object(), "a network host: {:?}", r[6]);
    assert!(r[7]["error"].as_str().unwrap().contains("connection refused"), "{:?}", r[7]);
    let (t, job) = &host.jobs[0];
    assert_eq!((t.uri.as_str(), t.host.as_str()), (p, "office.local"));
    assert_eq!(
        (job.name.as_str(), job.format, job.copies, job.document.as_slice()),
        ("Contact sheet", "application/pdf", 2, &b"%PDF-1.7\nhello"[..])
    );
    assert_eq!(
        job.options,
        PrintOptions {
            media_type: Some("photographic-glossy".into()),
            print_quality: Some(5),
            sides: Some("one-sided".into()),
            ..Default::default()
        }
    );
    let (_, jpeg) = &host.jobs[1];
    assert_eq!((jpeg.name.as_str(), jpeg.format), ("photo.jpg", "image/jpeg"));
    assert!(format!("{jpeg:?}").contains("8 bytes"), "a job's Debug leaves the bytes out");
    let log = m_log_lines(&root, &mut host);
    assert!(log.iter().any(|l| l.contains("printed") && l.contains("office.local")), "{log:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// The plug-in's log after one `print.send`: the host notes what it printed.
fn m_log_lines(root: &Path, host: &mut Fake) -> Vec<String> {
    let mut m = Manager::in_memory();
    let req = json!({"method": "print.send", "params": {"printer": "ipp://office.local/", "file": at(root, "page.pdf")}});
    m.install_bytes_by_user(&module(&manifest(root), &[req]), Some(grant(root)), false).unwrap();
    let _ = m.run_command(ID, "go", &json!({}), &[], host);
    m.get(ID).unwrap().log.iter().map(|l| l.text.clone()).collect()
}

/// An `ipps://` printer whose certificate nobody trusts: nothing is sent; with nobody to ask the
/// error names the fingerprint and the Print module; with the user there it is asked about;
/// trusted, the job goes through and the trust is listed; revoked, asked again. A printer reached
/// by its IPv6 address too.
#[test]
fn a_printer_certificate_the_user_trusts_is_printed_to() {
    let root = folder("cert");
    for (printer, host_name) in [("ipps://secure.local/ipp/print", "secure.local"), ("ipps://[::1]/ipp/print", "::1")] {
        let req = json!({"method": "print.send", "params": {"printer": printer, "file": at(&root, "page.pdf")}});
        let mut m = Manager::in_memory();
        m.install_bytes_by_user(&module(&manifest(&root), &[req]), Some(grant(&root)), false).unwrap();
        let mut host = Fake::default();

        let e = m.run_command(ID, "go", &json!({}), &[], &mut host).unwrap_err().to_string();
        assert!(e.contains(&fingerprint()) && e.contains("Print module") && e.contains("Nothing was sent") && e.contains("asked"), "{e}");
        assert!(host.jobs.is_empty());

        let (r, needs) = run_asking(&mut m, &mut host);
        assert!(r.unwrap_err().to_string().contains(&fingerprint()));
        let need = Request::value(Group::Certificate, format!("{host_name} {}", fingerprint()));
        assert_eq!(needs, vec![need.clone()], "{printer}");

        m.allow_by_user(ID, &need).unwrap();
        let (r, needs) = run_asking(&mut m, &mut host);
        assert!(needs.is_empty());
        assert_eq!(r.unwrap()["job"], 1);
        assert_eq!(host.jobs[0].0.pins, vec![fingerprint()]);
        let listed = m.get(ID).unwrap().requests();
        assert!(listed.iter().any(|r| r["group"] == "certificate" && r["host"] == host_name), "{listed:?}");

        m.revoke(ID, &need).unwrap();
        let (r, needs) = run_asking(&mut m, &mut host);
        assert!(r.is_err());
        assert_eq!(needs, vec![need]);
        // a certificate for a printer that's neither local nor a network host can't be trusted
        assert!(m.allow_by_user(ID, &Request::value(Group::Certificate, format!("far.example.org {}", fingerprint()))).is_err());
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Without `print` granted, or for a printer far away, nothing is sent; `print` needs the feature
/// in `requires`.
#[test]
fn printing_needs_its_permission_and_a_near_printer() {
    let root = folder("perms");
    let mut host = Fake::default();
    let send = |printer: &str| json!({"method": "print.send", "params": {"printer": printer, "file": at(&root, "page.pdf")}});
    let mut no_print = grant(&root);
    no_print.print = false;
    let r = run(&root, no_print, &[send("ipp://office.local/"), json!({"method": "print.printers", "params": null})], &mut host);
    assert!(r[0]["error"].as_str().unwrap().contains("not granted"), "{r:?}");
    assert!(r[1]["error"].as_str().unwrap().contains("not granted"), "{r:?}");
    let r = run(
        &root,
        grant(&root),
        &[
            send("ipp://printer.evil.org/"),
            send("ipp://8.8.8.8/"),
            json!({"method": "print.printers", "params": {"server": "cups.evil.org"}}),
            // a name without dots (search domains may take it anywhere), an address written as a number
            send("ipp://printer/"),
            send("ipp://0x08080808/"),
            send("ipp://0x7f000001/"),
            send("ipps://2130706433/"),
        ],
        &mut host,
    );
    for reply in &r {
        assert!(reply["error"].as_str().unwrap().contains("not on the local network"), "{reply}");
    }
    // on the local network, only the IPP port: no other service there gets the plug-in's bytes
    let r = run(
        &root,
        grant(&root),
        &[
            send("http://office.local:80/admin"),
            send("ipp://192.168.1.1:8080/"),
            json!({"method": "print.printers", "params": {"server": "localhost:11434"}}),
        ],
        &mut host,
    );
    for reply in &r {
        assert!(reply["error"].as_str().unwrap().contains("IPP port 631"), "{reply}");
    }
    assert!(host.jobs.is_empty() && host.asked.is_empty(), "nothing reached a printer");
    let bad = json!({"id": ID, "name": "Print", "version": "1.0.0", "permissions": {"print": true}}).to_string();
    let mut m = Manager::in_memory();
    let e = m.install_bytes_by_user(&module(&bad, &[]), None, false).unwrap_err().to_string();
    assert!(e.contains("\"print\" in `requires`"), "{e}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Hostile requests fail before anything is sent.
#[test]
fn hostile_requests_fail_before_anything_is_sent() {
    let root = folder("hostile");
    let outside = folder("hostile-outside");
    let p = "ipp://office.local/";
    let pdf = at(&root, "page.pdf");
    let send = |extra: Value| {
        let mut params = json!({"printer": p, "file": pdf});
        for (k, v) in extra.as_object().unwrap() {
            params[k] = v.clone();
        }
        json!({"method": "print.send", "params": params})
    };
    let bad: Vec<Value> = vec![
        json!({"method": "print.info", "params": null}),
        json!({"method": "print.info", "params": {}}),
        json!({"method": "print.info", "params": {"printer": 5}}),
        json!({"method": "print.info", "params": {"printer": "lpd://office.local/"}}),
        json!({"method": "print.info", "params": {"printer": "ipp://user:pw@office.local/"}}),
        json!({"method": "print.info", "params": {"printer": "ipp://office.local:0/"}}),
        // the host part is what the printer client contacts: nothing it reads differently
        json!({"method": "print.info", "params": {"printer": "ipp://office.local?.evil.example/"}}),
        json!({"method": "print.info", "params": {"printer": "ipp://office.local#.evil.example/"}}),
        json!({"method": "print.info", "params": {"printer": "ipp://office.local%2f@evil.example/"}}),
        json!({"method": "print.info", "params": {"printer": format!("ipp://office.local/{}", "x".repeat(2000))}}),
        json!({"method": "print.printers", "params": {"server": "a b"}}),
        json!({"method": "print.printers", "params": {"server": 631}}),
        json!({"method": "print.printers", "params": "x"}),
        send(json!({"file": at(&outside, "page.pdf")})),
        send(json!({"file": "relative.pdf"})),
        send(json!({"file": at(&root, "missing.pdf")})),
        send(json!({"file": at(&root, "notes.txt")})),
        send(json!({"file": at(&root, "notes.txt"), "format": "pdf"})),
        send(json!({"format": "jpeg"})),
        send(json!({"format": "tiff"})),
        send(json!({"copies": 0})),
        send(json!({"copies": 1000})),
        send(json!({"copies": -1})),
        send(json!({"copies": 1.5})),
        send(json!({"name": ""})),
        send(json!({"name": "a\u{7}b"})),
        send(json!({"name": "n".repeat(300)})),
        send(json!({"options": {"mediaType": "a b"}})),
        send(json!({"options": {"printQuality": 2}})),
        send(json!({"options": {"printQuality": "best"}})),
        send(json!({"options": {"colour": "red"}})),
        send(json!({"options": "glossy"})),
        json!({"method": "print.status", "params": {"printer": p}}),
        json!({"method": "print.status", "params": {"printer": p, "job": 0}}),
        json!({"method": "print.status", "params": {"printer": p, "job": -3}}),
        json!({"method": "print.status", "params": {"printer": p, "job": 4294967296u64}}),
    ];
    let mut host = Fake::default();
    for chunk in bad.chunks(16) {
        let r = run(&root, grant(&root), chunk, &mut host);
        assert_eq!(r.len(), chunk.len());
        for (req, reply) in chunk.iter().zip(&r) {
            assert!(reply.get("error").is_some(), "{req} → {reply}");
        }
    }
    assert!(host.jobs.is_empty() && host.asked.is_empty(), "everything is checked first: {:?}", host.asked);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

/// Without a host that prints (the default `HostApi`), every call is an error.
#[test]
fn without_printing_in_the_host_every_call_is_an_error() {
    let root = folder("none");
    let p = "ipp://office.local/";
    let reqs = [
        json!({"method": "print.printers", "params": {}}),
        json!({"method": "print.info", "params": {"printer": p}}),
        json!({"method": "print.send", "params": {"printer": p, "file": at(&root, "page.pdf")}}),
        json!({"method": "print.status", "params": {"printer": p, "job": 1}}),
    ];
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&module(&manifest(&root), &reqs), Some(grant(&root)), false).unwrap();
    let _ = m.run_command(ID, "go", &json!({}), &[], &mut lcc_plugins::NoHost);
    let r: Vec<Value> = m.get(ID).unwrap().log.iter().filter_map(|l| serde_json::from_str(&l.text).ok()).collect();
    assert_eq!(r.len(), 4);
    for reply in &r {
        assert!(reply["error"].as_str().unwrap().contains("not available"), "{reply}");
    }
    let _ = std::fs::remove_dir_all(&root);
}
