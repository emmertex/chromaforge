//! What a plug-in's call finds gone: its data file, a folder it was granted, a program it declares.
//! Each is said (in the plug-in's log, in `plugin.list`, in the error), never silent.

use std::path::{Path, PathBuf};

use lcc_plugins::{FsRoot, Manager, NoHost, Permissions, ProgramDecl};
use serde_json::{Value, json};

/// A module that sends `request` to the host and returns the reply as its own.
fn forwarding(manifest: &Value, request: &Value) -> Vec<u8> {
    let (manifest, request) = (manifest.to_string(), request.to_string());
    let esc = |s: &str| s.bytes().map(|b| format!("\\{b:02x}")).collect::<String>();
    let src = format!(
        r#"(module
  (import "host" "call" (func $call (param i32 i32) (result i32)))
  (import "host" "response" (func $response (param i32)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}")
  (data (i32.const 8192) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (local $n i32)
    (local.set $n (call $call (i32.const 8192) (i32.const {rl})))
    (call $response (i32.const 16384))
    (i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 16384))))"#,
        m = esc(&manifest),
        r = esc(&request),
        ml = manifest.len(),
        rl = request.len()
    );
    wat::parse_str(&src).unwrap()
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lcc-plugins-resources-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn log_text(m: &Manager, id: &str) -> String {
    m.get(id).unwrap().log.iter().map(|l| l.text.clone()).collect::<Vec<_>>().join("\n")
}

fn plain(id: &str) -> Vec<u8> {
    let manifest = json!({"id": id, "name": "Test", "version": "1.0.0", "permissions": {"catalog": true}, "commands": [{"id": "go", "label": "Go"}]});
    forwarding(&manifest, &json!({"method": "catalog.stats", "params": {}}))
}

struct Stats;
impl lcc_plugins::HostApi for Stats {
    fn catalog(&mut self, _: &str, _: &Value) -> Result<Value, String> {
        Ok(json!({"photos": 1}))
    }
}

#[test]
fn a_missing_data_file_starts_empty_says_so_in_the_log_and_writes_nothing() {
    let dir = folder("data");
    let mut m = Manager::open(&dir).unwrap();
    m.install_bytes_by_user(&plain("t.data"), Some(Permissions { catalog: true, ..Default::default() }), false).unwrap();
    let data = dir.join("data").join("t.data.json");
    assert!(!data.exists());
    m.run_command("t.data", "go", &json!({}), &[], &mut Stats).expect("a missing data file is not an error");
    let log = log_text(&m, "t.data");
    assert!(log.contains("t.data.json") && log.contains("no data file"), "the log says where and what: {log}");
    assert!(!data.exists(), "nothing is written until the plug-in saves something");
}

#[test]
fn a_corrupt_data_file_fails_the_call_naming_it_and_is_left_alone() {
    let dir = folder("corrupt");
    let mut m = Manager::open(&dir).unwrap();
    m.install_bytes_by_user(&plain("t.corrupt"), Some(Permissions { catalog: true, ..Default::default() }), false).unwrap();
    let data = dir.join("data").join("t.corrupt.json");
    std::fs::create_dir_all(data.parent().unwrap()).unwrap();
    std::fs::write(&data, b"{ not json").unwrap();
    let e = m.run_command("t.corrupt", "go", &json!({}), &[], &mut Stats).unwrap_err().to_string();
    assert!(e.contains("t.corrupt.json"), "the error names the file: {e}");
    assert_eq!(std::fs::read(&data).unwrap(), b"{ not json", "left as it was");
}

/// `t.fs`, granted `root` for reading, whose command reads `root/a.txt`.
fn with_folder(name: &str) -> (Manager, PathBuf) {
    let dir = folder(name);
    // outside the plug-ins folder: one inside it can't be granted
    let root = folder(&format!("{name}-granted"));
    std::fs::write(root.join("a.txt"), "hi").unwrap();
    let root_text = root.display().to_string();
    let manifest = json!({"id": "t.fs", "name": "Test", "version": "1.0.0",
        "permissions": {"fs": [{"path": root_text, "write": true}]}, "commands": [{"id": "go", "label": "Go"}]});
    let bytes = forwarding(&manifest, &json!({"method": "fs.readText", "params": {"path": root.join("a.txt")}}));
    let mut m = Manager::open(&dir).unwrap();
    let grant = Permissions { fs: vec![FsRoot { path: root_text, write: true }], ..Default::default() };
    m.install_bytes_by_user(&bytes, Some(grant), false).unwrap();
    (m, root)
}

fn fs_row(m: &Manager) -> Value {
    let info = m.get("t.fs").unwrap().info();
    info["requests"].as_array().unwrap().iter().find(|r| r["group"] == "fs").cloned().expect("an fs request")
}

#[test]
fn a_granted_folder_that_is_gone_is_marked_and_a_call_into_it_names_it() {
    let (mut m, root) = with_folder("gone");
    assert_eq!(fs_row(&m)["exists"], true, "{}", fs_row(&m));
    let first = m.run_command("t.fs", "go", &json!({}), &[], &mut NoHost);
    assert!(first.is_ok(), "the folder is there: the read works: {first:?}");

    std::fs::remove_dir_all(&root).unwrap();
    let row = fs_row(&m);
    assert_eq!(row["exists"], false, "marked as not found: {row}");
    assert_eq!(row["state"], "allowed", "the grant itself is kept: {row}");
    let e = m.run_command("t.fs", "go", &json!({}), &[], &mut NoHost).unwrap_err().to_string();
    assert!(e.contains(&root.display().to_string()) && e.contains("not there"), "the error names the folder and says it is missing: {e}");

    // put it back: the same grant works again
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.txt"), "hi").unwrap();
    assert_eq!(fs_row(&m)["exists"], true);
    assert!(m.run_command("t.fs", "go", &json!({}), &[], &mut NoHost).is_ok());
}

#[test]
fn a_program_that_is_not_installed_starts_nothing_and_leaves_no_run_folder() {
    let dir = folder("program");
    let runs = dir.join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    let decl = json!({"id": "conv", "name": "Converter", "linuxExe": "conv", "windowsExe": "conv.exe", "macBundleIds": ["org.example.conv"]});
    let manifest = json!({"id": "t.prog", "name": "Test", "version": "1.0.0", "requires": ["programs"],
        "permissions": {"programs": [decl]}, "commands": [{"id": "go", "label": "Go"}]});
    let bytes = forwarding(&manifest, &json!({"method": "program.start", "params": {"program": "conv"}}));
    let mut m = Manager::open(&dir).unwrap();
    m.set_runs_root(Some(runs.clone()));
    let grant = Permissions { programs: vec![serde_json::from_value::<ProgramDecl>(decl).unwrap()], ..Default::default() };
    m.install_bytes_by_user(&bytes, Some(grant), false).unwrap();
    let e = m.run_command("t.prog", "go", &json!({}), &[], &mut NoHost).unwrap_err().to_string();
    assert!(e.contains("Converter is not installed"), "{e}");
    assert_eq!(std::fs::read_dir(&runs).unwrap().count(), 0, "no run folder is left behind in {}", Path::new(&runs).display());
}

#[test]
fn a_gone_inner_folder_under_a_granted_outer_one_does_not_block_the_call() {
    let outer = folder("nested");
    let inner = outer.join("old");
    let root = |p: &Path| FsRoot { path: p.display().to_string(), write: true };
    // `missing_root` takes a resolved path, as `check_path` gives it
    let target = std::fs::canonicalize(&outer).unwrap().join("old").join("x.txt");
    let both = Permissions { fs: vec![root(&outer), root(&inner)], ..Default::default() };
    assert_eq!(both.missing_root(&target, true), None, "the outer folder is there and holds the path");
    let only_inner = Permissions { fs: vec![root(&inner)], ..Default::default() };
    assert_eq!(only_inner.missing_root(&target, true), Some(inner.display().to_string().as_str()));
}

/// An outer folder that is there (read only) doesn't cover a write that only a gone inner folder grants.
#[test]
fn a_read_only_outer_folder_does_not_stand_in_for_a_gone_writable_inner_one() {
    let outer = folder("nested-rw");
    let target = std::fs::canonicalize(&outer).unwrap().join("old").join("x.txt");
    let perms = Permissions {
        fs: vec![FsRoot { path: outer.display().to_string(), write: false }, FsRoot { path: outer.join("old").display().to_string(), write: true }],
        ..Default::default()
    };
    assert_eq!(perms.missing_root(&target, false), None, "a read is covered by the outer folder");
    assert!(perms.missing_root(&target, true).is_some(), "a write is not");
}

/// Through a call: a stale inner folder under a granted outer one leaves a call into the inner path alone.
#[test]
fn a_call_under_a_gone_inner_folder_is_judged_by_the_outer_one() {
    let outer = folder("nested-call");
    let inner = outer.join("old");
    let (outer_text, inner_text) = (outer.display().to_string(), inner.display().to_string());
    let manifest = json!({"id": "t.nest", "name": "Test", "version": "1.0.0",
        "permissions": {"fs": [{"path": outer_text, "write": true}, {"path": inner_text, "write": true}]}, "commands": [{"id": "go", "label": "Go"}]});
    let bytes = forwarding(&manifest, &json!({"method": "fs.readText", "params": {"path": inner.join("x.txt")}}));
    let plugins = folder("nested-call-plugins");
    let mut m = Manager::open(&plugins).unwrap();
    let grant = Permissions { fs: vec![FsRoot { path: outer_text, write: true }, FsRoot { path: inner_text, write: true }], ..Default::default() };
    m.install_bytes_by_user(&bytes, Some(grant), false).unwrap();
    let e = m.run_command("t.nest", "go", &json!({}), &[], &mut NoHost).unwrap_err().to_string();
    assert!(!e.contains("not there"), "the outer folder holds the path, so it isn't called a missing folder: {e}");
}
