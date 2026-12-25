//! The value a plug-in's own `secrets.set` takes: the same ceiling (`MAX_SECRET_BYTES`) the user's
//! own command in the app (`plugin.setSecret`, `plugin_secrets.rs`) holds, and the one place they
//! differ on purpose: an empty value is an error here (`secrets.delete` removes a secret) while the
//! app's command reads an empty value as "delete". Both are pinned so neither drifts unseen.

use lcc_plugins::{HostApi, MAX_SECRET_BYTES, Manager, Permissions, SecretOp, SecretRequest};
use serde_json::{Value, json};

const ID: &str = "test.secretvalue";

fn module(manifest: &str, requests: &[Value]) -> Vec<u8> {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let texts: Vec<String> = requests.iter().map(|r| r.to_string()).collect();
    assert!(texts.iter().all(|t| t.len() < 32768 - 64), "requests must fit their slots");
    let data: String = texts.iter().enumerate().map(|(k, t)| format!("(data (i32.const {}) \"{}\")\n", 8192 + 32768 * k, esc(t))).collect();
    let mut body: String = texts
        .iter()
        .enumerate()
        .map(|(k, t)| {
            format!(
                "(local.set $n (call $call (i32.const {}) (i32.const {})))
                 (call $response (i32.const 524288))
                 (call $log (i32.const 524288) (local.get $n))\n",
                8192 + 32768 * k,
                t.len()
            )
        })
        .collect();
    body.push_str("(i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 524288))");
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
    wat::parse_str(&src).unwrap_or_else(|e| panic!("bad test WAT: {e}"))
}

/// Keeps what is set.
#[derive(Default)]
struct Store(Vec<(String, usize)>);

impl HostApi for Store {
    fn secret(&mut self, req: &SecretRequest) -> Result<Value, String> {
        if let SecretOp::Set(v) = &req.op {
            self.0.push((req.name.clone(), v.len()));
        }
        Ok(Value::Null)
    }
}

#[test]
fn a_plug_ins_secret_is_at_most_16_kib_and_never_empty() {
    let manifest = json!({"id": ID, "name": "Secrets", "version": "1.0.0", "requires": ["secrets"], "permissions": {"secrets": true},
        "commands": [{"id": "go", "label": "Go"}]})
    .to_string();
    let set = |v: String| json!({"method": "secrets.set", "params": {"name": "k", "value": v}});
    assert_eq!(MAX_SECRET_BYTES, 16 * 1024);
    let requests = [
        set("a".repeat(MAX_SECRET_BYTES)),
        set("a".repeat(MAX_SECRET_BYTES + 1)),
        set(String::new()),
        set("a".repeat(MAX_SECRET_BYTES - 1)),
        set("\u{e9}".repeat(MAX_SECRET_BYTES / 2)),
        set("\u{e9}".repeat(MAX_SECRET_BYTES / 2 + 1)),
    ];
    let mut m = Manager::in_memory();
    let grant = Permissions { secrets: true, ..Default::default() };
    m.install_bytes_by_user(&module(&manifest, &requests), Some(grant), false).unwrap();
    let mut host = Store::default();
    let _ = m.run_command(ID, "go", &json!({}), &[], &mut host);
    let replies: Vec<Value> = m.get(ID).unwrap().log.iter().filter_map(|l| serde_json::from_str(&l.text).ok()).collect();
    let err = |i: usize| replies[i]["error"].as_str().unwrap_or("").to_string();
    assert_eq!(replies.len(), 6, "{replies:?}");
    assert!(replies[0].get("error").is_none(), "exactly the cap is kept: {replies:?}");
    assert!(err(1).contains("at most 16384 bytes"), "one byte more is refused: {replies:?}");
    assert!(err(2).contains("`value` is empty; use secrets.delete"), "an empty value is not a delete here: {replies:?}");
    assert!(replies[3].get("error").is_none(), "{replies:?}");
    assert!(replies[4].get("error").is_none(), "the cap counts bytes: 8192 two-byte characters fit");
    assert!(err(5).contains("at most 16384 bytes"), "8193 two-byte characters don't");
    assert_eq!(
        host.0.iter().map(|(_, n)| *n).collect::<Vec<_>>(),
        [MAX_SECRET_BYTES, MAX_SECRET_BYTES - 1, MAX_SECRET_BYTES],
        "only what passed reached the store"
    );
}
