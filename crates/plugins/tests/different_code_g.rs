//! A grant is the user's yes for the code they saw: a command that installs different code (an
//! agent, a script: `plugin.install`, a command rollback, the control channel's Update All) starts
//! it with none of the grants the old code had, whatever the group. The user's own installs, and
//! the same code again, keep them.

use std::path::PathBuf;

use lcc_plugins::{FsRoot, Group, Manager, NoHost, Permissions, Request, cert_key, host_key_key};
use serde_json::{Value, json};

const ID: &str = "test.code";

/// A module answering every call with `{}`; `nop` changes its code without changing its manifest.
fn module(version: &str, nop: bool) -> Vec<u8> {
    let m = json!({
        "id": ID, "name": "Code", "version": version,
        "requires": ["secrets", "sftp", "folderSettings"],
        "permissions": {"catalog": true, "secrets": true, "network": ["api.example.com"], "sftp": ["files.example.com"], "fs": [{"path": root_text(), "write": true}]},
        "settings": [{"key": "inbox", "label": "Inbox", "type": "folder"}, {"key": "server", "label": "Server", "type": "host"}],
        "commands": [{"id": "go", "label": "Go"}],
    });
    let manifest = m.to_string();
    let esc = |s: &str| s.bytes().map(|b| format!("\\{b:02x}")).collect::<String>();
    let src = format!(
        r#"(module
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}")
  (data (i32.const 32768) "{{}}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) {nop} (i64.or (i64.shl (i64.const 2) (i64.const 32)) (i64.const 32768))))"#,
        m = esc(&manifest),
        ml = manifest.len(),
        nop = if nop { "(nop)" } else { "" },
    );
    wat::parse_str(&src).unwrap()
}

fn root() -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("plugin-different-code-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn root_text() -> String {
    root().display().to_string()
}

/// Everything the user can have allowed: all of it asked for by [`module`], or held by the user.
fn everything() -> Permissions {
    let key = "A".repeat(43);
    Permissions {
        catalog: true,
        secrets: true,
        network: vec!["api.example.com".into()],
        fs: vec![FsRoot { path: root_text(), write: true }],
        sftp: vec!["files.example.com".into()],
        certificates: vec![cert_key("api.example.com", &"ab".repeat(32)).unwrap()],
        host_keys: vec![host_key_key("files.example.com", 22, &format!("SHA256:{key}")).unwrap()],
        saved_servers: vec!["box".into()],
        ..Default::default()
    }
}

fn installed() -> Manager {
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&module("1.0.0", false), Some(everything()), false).unwrap();
    assert_eq!(m.get(ID).unwrap().grant, everything(), "the user's own install granted all of it");
    m
}

fn effective(m: &Manager) -> Permissions {
    m.get(ID).unwrap().effective()
}

/// Every group is dropped, not only programs, and the log says what.
#[test]
fn different_code_from_a_command_keeps_no_grant() {
    let mut m = installed();
    m.install_bytes(&module("1.0.1", true), None, false).unwrap();
    let i = m.get(ID).unwrap();
    assert!(i.grant.is_empty(), "nothing kept: {:?}", i.grant);
    assert!(effective(&m).is_empty());
    for what in [
        "catalog",
        "secrets",
        "network api.example.com",
        "fs ",
        "sftp files.example.com",
        "certificate api.example.com",
        "hostKey files.example.com",
        "savedServer box",
    ] {
        assert!(i.log.iter().any(|l| l.text.starts_with(what) && l.text.contains("code is different")), "the log names {what:?}: {:?}", i.log);
    }
    // the user allows again what it asks for, and only that
    m.allow_by_user(ID, &Request::group(Group::Catalog)).unwrap();
    assert!(effective(&m).catalog && !effective(&m).secrets);
}

/// A command can't hand the old grant back to different code by repeating it.
#[test]
fn a_command_cant_name_the_old_grant_for_different_code() {
    let mut m = installed();
    let kept = effective(&m);
    let e = m.install_bytes(&module("1.0.1", true), Some(kept), false).unwrap_err().to_string();
    assert!(e.contains("Plug-in Manager"), "{e}");
    assert_eq!(effective(&m), everything(), "a refused install changes nothing");
}

/// The same module again (a repair) and every install the user starts keep the grant.
#[test]
fn the_same_code_and_the_users_own_install_keep_the_grant() {
    let mut m = installed();
    m.install_bytes(&module("1.0.0", false), None, false).unwrap();
    assert_eq!(effective(&m), everything(), "the same module again");
    m.install_bytes_by_user(&module("1.0.1", true), None, false).unwrap();
    assert_eq!(effective(&m), everything(), "other code, the user's own install");
}

/// A command's rollback is different code too; the page's keeps the grant.
#[test]
fn a_command_rollback_keeps_no_grant() {
    for by_user in [true, false] {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("plugin-different-code-rollback-{by_user}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut m = Manager::open(&dir).unwrap();
        m.install_bytes_by_user(&module("1.0.0", false), Some(everything()), false).unwrap();
        m.install_bytes_by_user(&module("1.1.0", true), None, false).unwrap();
        if by_user {
            m.rollback_by_user(ID).unwrap();
            assert_eq!(effective(&m), everything(), "from the page");
        } else {
            m.rollback(ID).unwrap();
            assert!(effective(&m).is_empty(), "from a command: {:?}", effective(&m));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A folder or host the user chose is a grant too: not for different code from a command.
#[test]
fn a_chosen_folder_and_host_go_with_the_grant() {
    let chosen = root().join("chosen");
    std::fs::create_dir_all(&chosen).unwrap();
    let mut m = installed();
    m.set_chosen_by_user(ID, "inbox", Some(&chosen.display().to_string())).unwrap();
    m.set_chosen_by_user(ID, "server", Some("chosen.example.com")).unwrap();
    assert!(effective(&m).allows_host("chosen.example.com"));
    m.install_bytes_by_user(&module("1.0.1", true), None, false).unwrap();
    assert!(effective(&m).allows_host("chosen.example.com"), "the user's own install keeps the choice");
    m.install_bytes(&module("1.0.2", true), None, false).unwrap();
    assert!(!effective(&m).allows_host("chosen.example.com"), "a command's install clears it: {:?}", effective(&m));
    assert!(effective(&m).fs.iter().all(|f| f.path != chosen.display().to_string()));
    let values = Value::Object(m.settings(ID, &mut NoHost).unwrap().values);
    assert_eq!((values["inbox"].clone(), values["server"].clone()), (json!(""), json!("")), "{values}");
    assert!(m.get(ID).unwrap().log.iter().any(|l| l.text.contains("setting inbox: choice cleared")));
}
