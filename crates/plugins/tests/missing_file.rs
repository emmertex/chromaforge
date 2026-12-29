//! A plug-in whose module file is gone from the folder: listed as failed with its grant kept,
//! never called, removable, and loaded again with its grant when the file is put back.

use std::path::PathBuf;

use lcc_plugins::{Error, Manager, NoHost, Permissions};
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

fn plugin() -> Vec<u8> {
    module(&json!({"id": "t.gone", "name": "Test", "version": "1.0.0", "permissions": {"catalog": true}}))
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lcc-plugins-missing-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn plugins_json(dir: &std::path::Path) -> Value {
    serde_json::from_slice(&std::fs::read(dir.join("plugins.json")).unwrap()).unwrap()
}

/// A folder with `t.gone` installed and granted, its module then deleted.
fn gone(name: &str) -> (PathBuf, Vec<u8>, Value) {
    let dir = folder(name);
    let bytes = plugin();
    let mut m = Manager::open(&dir).unwrap();
    m.install_bytes_by_user(&bytes, Some(Permissions { catalog: true, ..Default::default() }), false).unwrap();
    let entry = plugins_json(&dir)["plugins"]["t.gone"].clone();
    assert_eq!(entry["grant"]["catalog"], true, "{entry}");
    drop(m);
    std::fs::remove_file(dir.join("t.gone.wasm")).unwrap();
    (dir, bytes, entry)
}

#[test]
fn an_entry_with_no_module_file_is_listed_as_file_missing_and_cannot_be_called() {
    let (dir, _, entry) = gone("list");
    let mut m = Manager::open(&dir).unwrap();
    assert!(m.get("t.gone").is_none(), "nothing is loaded from a missing file");
    let f = m.failed.iter().find(|f| f.id == "t.gone").expect("listed, with its id");
    assert!(f.file_missing());
    assert!(f.file.ends_with("t.gone.wasm") && f.error.contains("missing"), "{f:?}");
    assert!(f.error.contains("granted: catalog"), "what it had been granted is said: {}", f.error);
    assert_eq!(m.kept_grant("t.gone").map(|g| g.catalog), Some(true));
    // nothing runs for it: not listed as installed, nothing planned in the background
    assert_eq!(m.list().count(), 0);
    assert!(m.background_candidates().is_empty());
    assert!(matches!(m.set_auto_update("t.gone", true), Err(Error::NotFound(_))), "no automatic update for it");
    // a save nobody asked for keeps the grant
    m.install_bytes(&module(&json!({"id": "t.other", "name": "O", "version": "1.0.0"})), None, false).unwrap();
    assert_eq!(plugins_json(&dir)["plugins"]["t.gone"], entry, "grant and pin are kept");
    // calls fail naming the file
    let e = m.run_command("t.gone", "go", &json!({}), &[], &mut NoHost).unwrap_err();
    assert!(matches!(&e, Error::Failed(why) if why.contains("t.gone.wasm") && why.contains("missing")), "{e}");
}

#[test]
fn putting_the_file_back_loads_the_plug_in_with_its_grant() {
    let (dir, bytes, entry) = gone("back");
    drop(Manager::open(&dir).unwrap());
    std::fs::write(dir.join("t.gone.wasm"), bytes).unwrap();
    let m = Manager::open(&dir).unwrap();
    let p = m.get("t.gone").expect("loaded again");
    assert!(p.grant.catalog, "the grant is as it was");
    assert!(m.failed.iter().all(|f| f.id != "t.gone"), "the row goes: {:?}", m.failed);
    assert_eq!(plugins_json(&dir)["plugins"]["t.gone"]["grant"], entry["grant"]);
}

#[test]
fn removing_a_file_missing_plug_in_deletes_its_entry_and_data_unless_kept() {
    let (dir, _, _) = gone("remove");
    std::fs::create_dir_all(dir.join("data")).unwrap();
    std::fs::write(dir.join("data/t.gone.json"), "{}").unwrap();
    let mut m = Manager::open(&dir).unwrap();
    m.uninstall_with("t.gone", true).unwrap();
    assert!(plugins_json(&dir)["plugins"].get("t.gone").is_none(), "entry, grant and pin go");
    assert!(dir.join("data/t.gone.json").exists(), "data is kept when asked");
    assert!(m.failed.iter().all(|f| f.id != "t.gone"));
    // data goes when not kept
    let (dir, _, _) = gone("remove2");
    std::fs::create_dir_all(dir.join("data")).unwrap();
    std::fs::write(dir.join("data/t.gone.json"), "{}").unwrap();
    let mut m = Manager::open(&dir).unwrap();
    m.uninstall("t.gone").unwrap();
    assert!(!dir.join("data/t.gone.json").exists());
}

#[test]
fn an_id_that_cannot_name_a_file_is_kept_and_never_reaches_outside_the_folder() {
    let (dir, _, entry) = gone("hostile");
    let outside = dir.parent().unwrap().join(format!("lcc-missing-outside-{}.wasm", std::process::id()));
    std::fs::write(&outside, b"x").unwrap();
    let name = outside.file_name().unwrap().to_string_lossy().trim_end_matches(".wasm").to_string();
    let hostile = format!("../{name}");
    let mut state = plugins_json(&dir);
    state["plugins"][hostile.as_str()] = entry.clone();
    state["plugins"][""] = entry;
    std::fs::write(dir.join("plugins.json"), state.to_string()).unwrap();
    let mut m = Manager::open(&dir).unwrap();
    assert!(m.failed.iter().all(|f| f.id == "t.gone"), "no row for an id that is no file name: {:?}", m.failed);
    assert!(m.uninstall(&hostile).is_err(), "nothing to remove by that id");
    m.install_bytes(&plugin(), None, false).unwrap();
    assert!(outside.exists(), "nothing outside the folder is touched");
    assert!(plugins_json(&dir)["plugins"].get(&hostile).is_some(), "the entry is kept as it was: {}", plugins_json(&dir));
    let _ = std::fs::remove_file(&outside);
}

#[test]
fn an_unreadable_plugins_json_lists_nothing_and_is_not_overwritten() {
    let dir = folder("unreadable");
    std::fs::write(dir.join("plugins.json"), b"{ not json").unwrap();
    let m = Manager::open(&dir).unwrap();
    assert!(m.failed.is_empty());
    assert_eq!(std::fs::read(dir.join("plugins.json")).unwrap(), b"{ not json");
}

#[test]
fn removing_a_file_missing_plug_in_also_removes_its_settings_and_previous_version() {
    let (dir, _, _) = gone("remove3");
    for f in ["settings/t.gone.json", "previous/t.gone.wasm", "previous/t.gone.json", "data/t.gone.json"] {
        std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
        std::fs::write(dir.join(f), "{}").unwrap();
    }
    let mut m = Manager::open(&dir).unwrap();
    m.uninstall("t.gone").unwrap();
    for f in ["settings/t.gone.json", "previous/t.gone.wasm", "previous/t.gone.json", "data/t.gone.json"] {
        assert!(!dir.join(f).exists(), "{f} goes with it");
    }
}
