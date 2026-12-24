//! How the grant model shows itself to the user: a folder an update made writable is not "allowed"
//! until its write is granted, a revoked host takes the trust in its certificates with it, and
//! background work that can't be saved says so in the plug-in's log.

use std::path::PathBuf;

use lcc_plugins::{FsRoot, Group, Manager, Permissions, Request, RequestState, cert_key};
use serde_json::{Value, json};

const ID: &str = "test.model";

/// A module whose command `go` sends `request` to the host and returns the reply.
fn module(manifest: &Value, request: &Value) -> Vec<u8> {
    let (manifest, request) = (manifest.to_string(), request.to_string());
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let src = format!(
        r#"(module
  (import "host" "call" (func $call (param i32 i32) (result i32)))
  (import "host" "response" (func $response (param i32)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}")
  (data (i32.const 8192) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64)
    (i64.or (i64.shl (i64.const {mlen}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param $n i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param $ptr i32) (param $len i32) (result i64) (local $n i32)
    (local.set $n (call $call (i32.const 8192) (i32.const {rlen})))
    (call $response (i32.const 16384))
    (i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 16384))))"#,
        m = esc(&manifest),
        r = esc(&request),
        mlen = manifest.len(),
        rlen = request.len()
    );
    wat::parse_str(&src).unwrap_or_else(|e| panic!("bad test WAT: {e}\n{src}"))
}

fn folder(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("plugin-model-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn manifest(version: &str, extra: Value) -> Value {
    let mut m = json!({"id": ID, "name": "Model", "version": version, "commands": [{"id": "go", "label": "Go"}]});
    m.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    m
}

/// An update that turns a read-only folder into a writable one: it isn't allowed as it is asked
/// for until the user allows it, and allowing it grants the write.
#[test]
fn a_folder_an_update_made_writable_is_not_allowed_until_its_write_is() {
    let root = folder("write").display().to_string();
    let ask = |version: &str, write: bool| {
        module(&manifest(version, json!({"permissions": {"fs": [{"path": root, "write": write}]}})), &json!({"method": "x"}))
    };
    let r = Request::value(Group::Fs, root.clone());
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(
        &ask("1.0.0", false),
        Some(Permissions { fs: vec![FsRoot { path: root.clone(), write: false }], ..Default::default() }),
        false,
    )
    .unwrap();
    assert_eq!(m.get(ID).unwrap().state(&r), RequestState::Allowed);
    m.install_bytes_by_user(&ask("1.1.0", true), None, false).unwrap();
    let i = m.get(ID).unwrap();
    assert_eq!(i.effective().fs, vec![FsRoot { path: root.clone(), write: false }], "the grant stays read-only");
    assert_eq!(i.state(&r), RequestState::Never, "the write it now asks for was never allowed");
    assert_eq!(i.requests()[0]["state"], "never");
    m.allow_by_user(ID, &r).unwrap();
    let i = m.get(ID).unwrap();
    assert_eq!(i.state(&r), RequestState::Allowed);
    assert_eq!(i.effective().fs, vec![FsRoot { path: root, write: true }]);
}

/// The trust in a server's certificate goes with the host it was for.
#[test]
fn revoking_a_host_forgets_the_certificates_trusted_for_it() {
    let cert = cert_key("a.example.com", &"ab".repeat(32)).unwrap();
    let m1 = manifest("1.0.0", json!({"requires": ["httpFiles"], "permissions": {"network": ["a.example.com"]}}));
    let mut m = Manager::in_memory();
    let grant = Permissions { network: vec!["a.example.com".into()], certificates: vec![cert.clone()], ..Default::default() };
    m.install_bytes_by_user(&module(&m1, &json!({})), Some(grant), false).unwrap();
    assert_eq!(m.get(ID).unwrap().effective().certificates, vec![cert.clone()]);
    m.revoke(ID, &Request::value(Group::Network, "a.example.com")).unwrap();
    assert!(m.get(ID).unwrap().grant.certificates.is_empty(), "the trust went with the host");
    // allowed again, the certificate is a new decision
    m.allow_by_user(ID, &Request::value(Group::Network, "a.example.com")).unwrap();
    assert!(m.get(ID).unwrap().effective().certificates.is_empty());
    // denied is the same
    let mut m = Manager::in_memory();
    let grant = Permissions { network: vec!["a.example.com".into()], certificates: vec![cert], ..Default::default() };
    m.install_bytes_by_user(&module(&m1, &json!({})), Some(grant), false).unwrap();
    m.deny_by_user(ID, &Request::value(Group::Network, "a.example.com"), "2026-12-24").unwrap();
    assert!(m.get(ID).unwrap().grant.certificates.is_empty());
}

/// A call that started a timer has answered that it did; when the list of them can't be saved the
/// plug-in's log says they stop with the app.
#[cfg(unix)]
#[test]
fn background_work_that_cant_be_saved_is_in_the_plugins_log() {
    let dir = folder("unsaved");
    let mut m = Manager::open(&dir).unwrap();
    let man = manifest("1.0.0", json!({"requires": ["timers"], "hooks": {"timer": true}}));
    m.install_bytes_by_user(&module(&man, &json!({"method": "timer.start", "params": {"id": "t", "everySeconds": 60}})), None, false).unwrap();
    // a folder where plugins.json goes: the atomic rename over it fails
    let state = dir.join("plugins.json");
    std::fs::remove_file(&state).unwrap();
    std::fs::create_dir(&state).unwrap();
    let r = m.run_command(ID, "go", &json!({}), &[], &mut lcc_plugins::NoHost);
    assert!(r.is_ok(), "the timer started: {r:?}");
    let log = &m.get(ID).unwrap().log;
    assert!(log.iter().any(|l| l.text.contains("watches and timers couldn't be saved") && l.text.contains("plugins.json")), "{log:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
