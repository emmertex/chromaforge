//! Installing a plug-in never writes over a module that holds another plug-in's id: a module copied
//! into the folder under the name `<id>.wasm` stays as it was, and the install says which file.

use std::path::PathBuf;

use lcc_plugins::{Error, Manager};
use serde_json::{Value, json};

/// A module whose manifest is `manifest`; it answers every call with `{}`.
fn module(manifest: &Value) -> Vec<u8> {
    let manifest = manifest.to_string();
    let esc = |s: &str| s.bytes().map(|b| format!("\\{b:02x}")).collect::<String>();
    let src = format!(
        r#"(module
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}")
  (data (i32.const 32768) "{{}}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const 2) (i64.const 32)) (i64.const 32768))))"#,
        m = esc(&manifest),
        ml = manifest.len()
    );
    wat::parse_str(&src).unwrap()
}

fn plugin(id: &str, version: &str) -> Vec<u8> {
    module(&json!({"id": id, "name": id, "version": version, "commands": [{"id": "go", "label": "Go"}]}))
}

fn folder(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("plugin-id-clash-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn an_install_never_replaces_a_module_with_another_id() {
    let dir = folder("other");
    let other = plugin("test.other", "1.0.0");
    // copied in by hand under the name the new plug-in would be written to
    std::fs::write(dir.join("test.mine.wasm"), &other).unwrap();
    let mut m = Manager::open(&dir).unwrap();
    assert!(m.get("test.other").is_some(), "the copied-in module loads under its own id");

    let e = m.install_bytes(&plugin("test.mine", "1.0.0"), None, false).unwrap_err();
    let text = e.to_string();
    assert!(matches!(e, Error::Io(_)), "{text}");
    assert!(text.contains("test.mine.wasm") && text.contains("test.other"), "names the file and the other id: {text}");
    assert_eq!(std::fs::read(dir.join("test.mine.wasm")).unwrap(), other, "the other module is left as it was");
    assert!(m.get("test.other").is_some() && m.get("test.mine").is_none());
}

#[test]
fn the_same_id_in_its_own_file_still_installs_and_updates() {
    let dir = folder("same");
    let mut m = Manager::open(&dir).unwrap();
    m.install_bytes(&plugin("test.mine", "1.0.0"), None, false).unwrap();
    m.install_bytes(&plugin("test.mine", "1.1.0"), None, false).unwrap();
    assert_eq!(m.get("test.mine").unwrap().plugin.manifest().version, "1.1.0");
    // a file that isn't a module is replaced, as before: it is no one's
    std::fs::write(dir.join("test.junk.wasm"), b"not a module").unwrap();
    m.install_bytes(&plugin("test.junk", "1.0.0"), None, false).unwrap();
    assert!(m.get("test.junk").is_some());
}
