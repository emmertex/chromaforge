//! The `sftp.*` host calls (host feature `sftp`) against a fake host whose "server" is a map in
//! memory: permissions per host, host keys the user trusts (asked about like any permission),
//! logins from the plug-in's secrets, a key file or a saved upload server, one connection reused
//! for the whole call, streamed transfers into the granted folder, and hostile requests failing
//! before anything is sent or written. The real connection (russh) is tested in `lcc-webgallery`
//! (`sftp::tests`) and the engine against an in-process SFTP server.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use lcc_plugins::sftp::{Method, SavedServer, SftpConn, SftpEntry, SftpLogin, SftpOpenError, SftpStat, SftpTarget};
use lcc_plugins::{Begun, Group, HostApi, Manager, Permissions, Request};
use serde_json::{Value, json};

const ID: &str = "test.sftp";

fn key() -> String {
    format!("SHA256:{}", "k".repeat(43))
}

fn other_key() -> String {
    format!("SHA256:{}", "o".repeat(43))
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

/// A plug-in asking for `sftp` to `*.example.org` and 127.0.0.1, its secrets and folder `root`
/// (writable).
fn manifest(root: &Path) -> String {
    json!({"id": ID, "name": "SFTP", "version": "1.0.0", "requires": ["sftp", "secrets"],
        "permissions": {"sftp": ["*.example.org", "127.0.0.1"], "secrets": true, "fs": [{"path": root, "write": true}]},
        "commands": [{"id": "go", "label": "Go"}]})
    .to_string()
}

/// Everything the manifest asks for but host keys.
fn grant(root: &Path) -> Permissions {
    Permissions {
        sftp: vec!["*.example.org".into(), "127.0.0.1".into()],
        secrets: true,
        fs: vec![lcc_plugins::FsRoot { path: root.display().to_string(), write: true }],
        ..Default::default()
    }
}

/// [`grant`] with the saved server "Studio" lent to the plug-in.
fn lending(root: &Path) -> Permissions {
    let mut g = grant(root);
    g.saved_servers.push("studio".into());
    g
}

/// [`grant`] with the fake server's key trusted.
fn trusting(root: &Path) -> Permissions {
    let mut g = grant(root);
    g.host_keys.push(format!("files.example.org:22 {}", key()));
    g
}

fn folder(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lcc-plugins-sftp-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

fn at(root: &Path, rest: &str) -> String {
    root.join(rest).display().to_string()
}

/// The fake server's files and folders (absolute paths; `/` is always there).
#[derive(Default, Debug)]
struct Remote {
    files: BTreeMap<String, Vec<u8>>,
    dirs: BTreeSet<String>,
}

fn norm(p: &str) -> String {
    let parts: Vec<&str> = p.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    format!("/{}", parts.join("/"))
}

fn parent(p: &str) -> String {
    match p.rsplit_once('/') {
        Some(("", _)) | None => "/".into(),
        Some((d, _)) => d.into(),
    }
}

struct Conn(Arc<Mutex<Remote>>);

impl SftpConn for Conn {
    fn is_closed(&self) -> bool {
        false
    }
    fn stat(&mut self, path: &str) -> Result<Option<SftpStat>, String> {
        let r = self.0.lock().unwrap();
        let p = norm(path);
        if p == "/" || r.dirs.contains(&p) {
            return Ok(Some(SftpStat { dir: true, size: 0, mtime: Some(1) }));
        }
        Ok(r.files.get(&p).map(|f| SftpStat { dir: false, size: f.len() as u64, mtime: Some(2) }))
    }
    fn list(&mut self, path: &str, max: usize) -> Result<Vec<SftpEntry>, String> {
        let r = self.0.lock().unwrap();
        let p = norm(path);
        if p != "/" && !r.dirs.contains(&p) {
            return Err(format!("no folder {p}"));
        }
        let name = |s: &str| s.rsplit('/').next().unwrap_or(s).to_string();
        let mut out: Vec<SftpEntry> = r
            .dirs
            .iter()
            .filter(|d| parent(d) == p)
            .map(|d| SftpEntry { name: name(d), stat: SftpStat { dir: true, size: 0, mtime: Some(1) } })
            .collect();
        out.extend(
            r.files
                .iter()
                .filter(|(f, _)| parent(f) == p)
                .map(|(f, d)| SftpEntry { name: name(f), stat: SftpStat { dir: false, size: d.len() as u64, mtime: Some(2) } }),
        );
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out.truncate(max);
        Ok(out)
    }
    fn mkdir(&mut self, path: &str) -> Result<(), String> {
        let mut r = self.0.lock().unwrap();
        let p = norm(path);
        let par = parent(&p);
        if r.dirs.contains(&p) || r.files.contains_key(&p) || (par != "/" && !r.dirs.contains(&par)) {
            return Err(format!("cannot create {p}"));
        }
        r.dirs.insert(p);
        Ok(())
    }
    fn rename(&mut self, from: &str, to: &str, replace: bool) -> Result<(), String> {
        let mut r = self.0.lock().unwrap();
        if !replace && r.files.contains_key(&norm(to)) {
            return Err("the server refuses: something is at the new name".into());
        }
        let data = r.files.remove(&norm(from)).ok_or("no such file")?;
        r.files.insert(norm(to), data);
        Ok(())
    }
    fn remove(&mut self, path: &str, dir: bool) -> Result<(), String> {
        let mut r = self.0.lock().unwrap();
        let p = norm(path);
        let gone = if dir { r.dirs.remove(&p) } else { r.files.remove(&p).is_some() };
        if gone { Ok(()) } else { Err(format!("cannot delete {p}")) }
    }
    fn upload(&mut self, from: &mut dyn Read, to: &str, overwrite: bool, tick: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        let p = norm(to);
        if !overwrite && self.0.lock().unwrap().files.contains_key(&p) {
            return Err("something is there already".into());
        }
        let mut data = Vec::new();
        let mut buf = [0u8; 4];
        loop {
            if !tick(data.len() as u64) {
                return Err("cancelled".into());
            }
            let n = from.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
        }
        let n = data.len() as u64;
        self.0.lock().unwrap().files.insert(p, data);
        Ok(n)
    }
    fn download(&mut self, from: &str, to: &mut dyn Write, tick: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        let data = self.0.lock().unwrap().files.get(&norm(from)).cloned().ok_or("no such file")?;
        for (i, c) in data.chunks(4).enumerate() {
            if !tick((i * 4) as u64) {
                return Err("cancelled".into());
            }
            to.write_all(c).map_err(|e| e.to_string())?;
        }
        Ok(data.len() as u64)
    }
}

/// A host whose SFTP server is [`Remote`], with host key [`key`]; it keeps the plug-in's secrets
/// and one saved upload server, "Studio".
struct Fake {
    remote: Arc<Mutex<Remote>>,
    opened: Vec<SftpTarget>,
    secrets: BTreeMap<String, String>,
    saved: SavedServer,
    /// Each saved-server lookup: its name and whether the login was read.
    lookups: Vec<(String, bool)>,
}

impl Fake {
    fn new() -> Fake {
        Fake {
            remote: Arc::default(),
            opened: Vec::new(),
            secrets: BTreeMap::from([("pw".to_string(), "hunter22".to_string()), ("phrase".to_string(), "open sesame".to_string())]),
            saved: SavedServer {
                host: "files.example.org".into(),
                port: 2222,
                user: "studio".into(),
                path: "/srv/www".into(),
                pin: key(),
                login: Some(SftpLogin::Password("saved-password".into())),
            },
            lookups: Vec::new(),
        }
    }
}

impl HostApi for Fake {
    fn secret(&mut self, req: &lcc_plugins::SecretRequest) -> Result<Value, String> {
        Ok(self.secrets.get(&req.name).map_or(Value::Null, |v| json!(v)))
    }
    fn sftp_host_key(&mut self, _host: &str, _port: u16) -> Result<String, String> {
        Ok(key())
    }
    fn sftp_open(&mut self, target: &SftpTarget) -> Result<Box<dyn SftpConn>, SftpOpenError> {
        if !target.pins.contains(&key()) {
            return Err(SftpOpenError::HostKey { fingerprint: key() });
        }
        self.opened.push(target.clone());
        Ok(Box::new(Conn(self.remote.clone())))
    }
    fn sftp_server(&mut self, name: &str, login: bool) -> Result<SavedServer, String> {
        self.lookups.push((name.to_string(), login));
        if !name.eq_ignore_ascii_case("studio") {
            return Err(format!("no upload server `{name}`"));
        }
        let mut s = self.saved.clone();
        if !login {
            s.login = None;
        }
        Ok(s)
    }
}

fn server() -> Value {
    json!({"host": "files.example.org", "user": "me", "passwordSecret": "pw"})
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

/// Folders, an upload, a listing, a rename, a download into the granted folder and a removal, all
/// over one connection, logged in with the plug-in's secret.
#[test]
fn files_go_up_and_come_back_over_one_connection() {
    let root = folder("files");
    std::fs::write(root.join("photo.jpg"), b"0123456789abcdef").unwrap();
    let s = server();
    let mut host = Fake::new();
    let r = run(
        &root,
        trusting(&root),
        &[
            json!({"method": "sftp.mkdir", "params": {"server": s, "path": "/up/2026/12", "parents": true}}),
            json!({"method": "sftp.mkdir", "params": {"server": s, "path": "/up/2026/12", "parents": true}}),
            json!({"method": "sftp.upload", "params": {"server": s, "from": at(&root, "photo.jpg"), "to": "/up/2026/12/photo.jpg"}}),
            json!({"method": "sftp.upload", "params": {"server": s, "from": at(&root, "photo.jpg"), "to": "/up/2026/12/photo.jpg"}}),
            json!({"method": "sftp.list", "params": {"server": s, "path": "/up/2026/12"}}),
            json!({"method": "sftp.stat", "params": {"server": s, "path": "/up/2026/12/photo.jpg"}}),
            json!({"method": "sftp.stat", "params": {"server": s, "path": "/up/nothing"}}),
            json!({"method": "sftp.rename", "params": {"server": s, "from": "/up/2026/12/photo.jpg", "to": "/up/2026/12/kept.jpg"}}),
            json!({"method": "sftp.download", "params": {"server": s, "from": "/up/2026/12/kept.jpg", "to": at(&root, "back.jpg")}}),
            json!({"method": "sftp.download", "params": {"server": s, "from": "/up/2026/12/kept.jpg", "to": at(&root, "back.jpg")}}),
            json!({"method": "sftp.remove", "params": {"server": s, "path": "/up/2026/12/kept.jpg"}}),
            json!({"method": "sftp.remove", "params": {"server": s, "path": "/up/2026/12/kept.jpg"}}),
            json!({"method": "sftp.hostKey", "params": {"server": {"host": "files.example.org"}}}),
            json!({"method": "sftp.upload", "params": {"server": s, "from": at(&root, "photo.jpg"), "to": "/up/a.jpg"}}),
            json!({"method": "sftp.upload", "params": {"server": s, "from": at(&root, "photo.jpg"), "to": "/up/b.jpg"}}),
            json!({"method": "sftp.rename", "params": {"server": s, "from": "/up/a.jpg", "to": "/up/b.jpg"}}),
            json!({"method": "sftp.rename", "params": {"server": s, "from": "/up/a.jpg", "to": "/up/b.jpg", "overwrite": true}}),
            json!({"method": "sftp.rename", "params": {"server": s, "from": "/up/b.jpg", "to": "/up/2026", "overwrite": true}}),
            json!({"method": "sftp.rename", "params": {"server": s, "from": "/up/b.jpg", "to": "/up/c.jpg", "overwrite": "yes"}}),
        ],
        &mut host,
    );
    assert_eq!(r[0], json!({"ok": null}), "{r:?}");
    // a rename never replaces a file unless asked, nor a folder at all
    assert!(r[15]["error"].as_str().unwrap().contains("overwrite"), "{:?}", r[15]);
    assert_eq!(r[16], json!({"ok": null}), "{:?}", r[16]);
    assert!(r[17]["error"].as_str().unwrap().contains("folder"), "{:?}", r[17]);
    assert!(r[18]["error"].is_string(), "{:?}", r[18]);
    let names: Vec<String> = host.remote.lock().unwrap().files.keys().filter(|k| k.starts_with("/up/") && k.len() < 10).cloned().collect();
    assert_eq!(names, vec!["/up/b.jpg".to_string()]);
    assert_eq!(r[1], json!({"ok": null}), "an existing folder is fine with parents");
    assert_eq!(r[2], json!({"ok": {"size": 16}}));
    assert!(r[3]["error"].as_str().unwrap().contains("already"), "{:?}", r[3]);
    assert_eq!(r[4]["ok"], json!([{"name": "photo.jpg", "dir": false, "size": 16, "mtime": 2}]));
    assert_eq!(r[5]["ok"], json!({"size": 16, "mtime": 2, "dir": false}));
    assert_eq!(r[6], json!({"ok": null}));
    assert_eq!(r[7], json!({"ok": null}));
    assert_eq!(r[8], json!({"ok": {"size": 16}}));
    assert!(r[9]["error"].as_str().unwrap().contains("already there"), "never over a file: {:?}", r[9]);
    assert_eq!(r[10], json!({"ok": null}));
    assert!(r[11]["error"].as_str().unwrap().contains("nothing is there"), "{:?}", r[11]);
    assert_eq!(r[12]["ok"], json!({"host": "files.example.org", "port": 22, "fingerprint": key(), "trusted": true}));
    assert_eq!(std::fs::read(root.join("back.jpg")).unwrap(), b"0123456789abcdef");
    assert_eq!(host.opened.len(), 1, "one connection for the whole call");
    let t = &host.opened[0];
    assert_eq!((t.host.as_str(), t.port, t.user.as_str()), ("files.example.org", 22, "me"));
    assert_eq!(t.login, SftpLogin::Password("hunter22".into()));
    assert!(!format!("{:?}", t.login).contains("hunter22"), "a login's Debug hides the secret");
    let _ = std::fs::remove_dir_all(&root);
}

/// A saved upload server: its own host, port, folder (relative paths start there and every path
/// stays inside it), pinned key and login; the plug-in gives only its name.
#[test]
fn a_saved_server_brings_its_login_folder_and_pinned_key() {
    let root = folder("saved");
    std::fs::write(root.join("a.txt"), b"abc").unwrap();
    let mut host = Fake::new();
    host.remote.lock().unwrap().dirs.extend(["/srv".to_string(), "/srv/www".to_string(), "/srv/www/sub".to_string()]);
    host.remote.lock().unwrap().files.insert("/etc/passwd".into(), b"root".to_vec());
    let r = run(
        &root,
        lending(&root),
        &[
            json!({"method": "sftp.hostKey", "params": {"server": "Studio"}}),
            json!({"method": "sftp.upload", "params": {"server": "STUDIO", "from": at(&root, "a.txt"), "to": "a.txt"}}),
            json!({"method": "sftp.stat", "params": {"server": "nope", "path": "/"}}),
            json!({"method": "sftp.stat", "params": {"server": "studio", "path": "/srv/www/sub"}}),
            json!({"method": "sftp.stat", "params": {"server": "studio", "path": "/etc/passwd"}}),
            json!({"method": "sftp.stat", "params": {"server": "studio", "path": "../../etc/passwd"}}),
            json!({"method": "sftp.stat", "params": {"server": "studio", "path": "/srv/www/../../etc/passwd"}}),
            json!({"method": "sftp.stat", "params": {"server": "studio", "path": "/srv/wwwx"}}),
        ],
        &mut host,
    );
    assert_eq!(r[0]["ok"], json!({"host": "files.example.org", "port": 2222, "fingerprint": key(), "trusted": true}), "{r:?}");
    assert_eq!(host.lookups.first(), Some(&("Studio".to_string(), false)), "sftp.hostKey never reads the login");
    assert_eq!(host.lookups.iter().filter(|(_, login)| *login).count(), 1, "read once, to log in: {:?}", host.lookups);
    assert_eq!(r[1], json!({"ok": {"size": 3}}), "{r:?}");
    assert!(host.remote.lock().unwrap().files.contains_key("/srv/www/a.txt"));
    assert!(r[2]["error"].as_str().unwrap().contains("no upload server"), "{:?}", r[2]);
    assert_eq!(r[3]["ok"]["dir"], true, "{:?}", r[3]);
    for bad in &r[4..] {
        assert!(bad["error"].as_str().unwrap().contains("outside the saved server's folder"), "{bad}");
    }
    let t = &host.opened[0];
    assert_eq!((t.port, t.user.as_str(), &t.login), (2222, "studio", &SftpLogin::Password("saved-password".into())));
    assert_eq!(host.opened.len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

/// A saved server's login is the user's: lent to the plug-in by name, asked about when a command
/// they started names it, never read (nor its host told) before that.
#[test]
fn a_saved_server_is_used_only_once_the_user_lends_it() {
    let root = folder("lend");
    let req = json!({"method": "sftp.stat", "params": {"server": "Studio", "path": "/srv/www"}});
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&module(&manifest(&root), &[req]), Some(grant(&root)), false).unwrap();
    let mut host = Fake::new();
    host.remote.lock().unwrap().dirs.extend(["/srv".to_string(), "/srv/www".to_string()]);
    let e = m.run_command(ID, "go", &json!({}), &[], &mut host).unwrap_err().to_string();
    assert!(e.contains("savedServer studio") && !e.contains("files.example.org"), "{e}");
    assert!(host.opened.is_empty() && host.lookups.iter().all(|(_, login)| !login), "no login read: {:?}", host.lookups);
    let (r, needs) = run_asking(&mut m, &mut host);
    assert!(r.is_err());
    let need = Request::value(Group::SavedServer, "studio");
    assert_eq!(needs, vec![need.clone()]);
    m.allow_by_user(ID, &need).unwrap();
    let (r, needs) = run_asking(&mut m, &mut host);
    assert!(needs.is_empty());
    assert_eq!(r.unwrap()["dir"], true);
    assert_eq!(host.lookups.iter().filter(|(_, login)| *login).count(), 1, "the login read once, to log in");
    assert!(m.get(ID).unwrap().requests().iter().any(|r| r["group"] == "savedServer" && r["value"] == "studio"));
    // nor can a command lend one
    let mut more = lending(&root);
    more.saved_servers.push("other".into());
    assert!(m.set_grant(ID, more).is_err(), "only the user lends a saved server");

    // a saved server whose host isn't one of the plug-in's: refused without telling the host
    let mut elsewhere = Fake::new();
    elsewhere.saved.host = "nas.private.lan".into();
    let r = run(&root, lending(&root), &[json!({"method": "sftp.stat", "params": {"server": "studio", "path": "www"}})], &mut elsewhere);
    let e = r[0]["error"].as_str().unwrap();
    assert!(e.contains("not on one of the `sftp` hosts") && !e.contains("nas.private.lan"), "{e}");
    assert!(elsewhere.opened.is_empty() && elsewhere.lookups.iter().all(|(_, login)| !login));
    let _ = std::fs::remove_dir_all(&root);
}

/// A private key file the plug-in may read, its passphrase one of its secrets.
#[test]
fn a_key_file_logs_in_with_its_passphrase() {
    let root = folder("key");
    std::fs::write(root.join("id_ed25519"), "-----BEGIN OPENSSH PRIVATE KEY-----\nx\n").unwrap();
    let mut host = Fake::new();
    let s = json!({"host": "files.example.org", "user": "me", "keyFile": at(&root, "id_ed25519"), "passphraseSecret": "phrase"});
    let r = run(&root, trusting(&root), &[json!({"method": "sftp.stat", "params": {"server": s, "path": "/"}})], &mut host);
    assert_eq!(r[0]["ok"]["dir"], true, "{r:?}");
    assert_eq!(
        host.opened[0].login,
        SftpLogin::Key { pem: "-----BEGIN OPENSSH PRIVATE KEY-----\nx\n".into(), passphrase: Some("open sesame".into()) }
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// An unknown host key: nothing is sent; with nobody to ask the error names the fingerprint; with
/// the user there it is asked about; trusted, the call goes through and the trust is listed;
/// revoked, asked again; denied, refused quietly. A key that changed from a saved server's pin
/// says so.
#[test]
fn a_host_key_the_user_trusts_is_logged_in_to_and_one_they_dont_isnt() {
    let root = folder("hostkey");
    let req = json!({"method": "sftp.stat", "params": {"server": server(), "path": "/"}});
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&module(&manifest(&root), &[req]), Some(grant(&root)), false).unwrap();
    let mut host = Fake::new();
    let mut fake_untrusted = Fake::new();
    fake_untrusted.saved.pin = other_key();

    let e = m.run_command(ID, "go", &json!({}), &[], &mut host).unwrap_err().to_string();
    assert!(e.contains(&key()) && e.contains("not trusted") && e.contains("asked"), "{e}");
    assert!(host.opened.is_empty() && host.remote.lock().unwrap().files.is_empty());

    let (r, needs) = run_asking(&mut m, &mut host);
    assert!(r.unwrap_err().to_string().contains(&key()));
    let need = Request::value(Group::HostKey, format!("files.example.org:22 {}", key()));
    assert_eq!(needs, vec![need.clone()]);

    m.allow_by_user(ID, &need).unwrap();
    let (r, needs) = run_asking(&mut m, &mut host);
    assert!(needs.is_empty());
    assert_eq!(r.unwrap()["dir"], true);
    let listed = m.get(ID).unwrap().requests();
    assert!(
        listed.iter().any(|r| r["group"] == "hostKey" && r["fingerprint"] == key() && r["host"] == "files.example.org" && r["port"] == 22),
        "{listed:?}"
    );

    m.revoke(ID, &need).unwrap();
    let (r, needs) = run_asking(&mut m, &mut host);
    assert!(r.is_err());
    assert_eq!(needs, vec![need.clone()]);

    m.deny_by_user(ID, &need, "2026-12-02").unwrap();
    let (r, needs) = run_asking(&mut m, &mut host);
    assert!(r.unwrap_err().to_string().contains("not granted"));
    assert!(needs.is_empty());

    // a key for a host the manifest doesn't reach over SFTP can't be allowed, nor a bad one
    assert!(m.allow_by_user(ID, &Request::value(Group::HostKey, format!("other.org:22 {}", key()))).is_err());
    assert!(m.allow_by_user(ID, &Request::value(Group::HostKey, "files.example.org:22 nope")).is_err());
    assert!(m.allow_by_user(ID, &Request::group(Group::HostKey)).is_err());
    // nor can a command add one
    assert!(m.set_grant(ID, trusting(&root)).is_err(), "only the user trusts a host key");

    // a saved server whose pin isn't the server's key: nothing sent, and only the app's own
    // command trusts another key (a key trusted for the plug-in doesn't count, nor is one asked for)
    let mut lent_and_trusting = lending(&root);
    lent_and_trusting.host_keys.push(format!("files.example.org:2222 {}", key()));
    let mut m = Manager::in_memory();
    let req = json!({"method": "sftp.stat", "params": {"server": "studio", "path": "www"}});
    m.install_bytes_by_user(&module(&manifest(&root), &[req]), Some(lending(&root)), false).unwrap();
    let (r, needs) = run_asking(&mut m, &mut fake_untrusted);
    let e = r.unwrap_err().to_string();
    assert!(e.contains(&key()) && e.contains("Trust Upload Server Host Key") && !e.contains(&other_key()), "{e}");
    assert!(needs.is_empty(), "no per-plug-in host key asked for: {needs:?}");
    assert!(fake_untrusted.opened.is_empty());
    let r = run(&root, lent_and_trusting, &[json!({"method": "sftp.stat", "params": {"server": "studio", "path": "www"}})], &mut fake_untrusted);
    assert!(r[0]["error"].as_str().unwrap().contains("Trust Upload Server Host Key"), "{r:?}");
    assert!(fake_untrusted.opened.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

/// A host outside `sftp`, or one the user hasn't allowed; a login without the `secrets`
/// permission or with a secret that isn't kept; writes in a prepare step.
#[test]
fn hosts_and_logins_need_their_permissions() {
    let root = folder("perms");
    let mut host = Fake::new();
    let stat = |s: Value| json!({"method": "sftp.stat", "params": {"server": s, "path": "/"}});
    let mut no_secrets = trusting(&root);
    no_secrets.secrets = false;
    let r = run(
        &root,
        trusting(&root),
        &[
            stat(json!({"host": "evil.org", "user": "me", "passwordSecret": "pw"})),
            stat(json!({"host": "files.example.org", "user": "me", "passwordSecret": "missing"})),
        ],
        &mut host,
    );
    assert!(r[0]["error"].as_str().unwrap().contains("not one of the `sftp` hosts"), "{r:?}");
    assert!(r[1]["error"].as_str().unwrap().contains("no secret named"), "{r:?}");
    let r = run(&root, no_secrets, &[stat(server())], &mut host);
    assert!(r[0]["error"].as_str().unwrap().contains("secrets"), "{r:?}");
    let mut only_files = trusting(&root);
    only_files.sftp = vec!["127.0.0.1".into()];
    let r = run(&root, only_files, &[stat(server())], &mut host);
    assert!(r[0]["error"].as_str().unwrap().contains("not granted"), "{r:?}");
    assert!(host.opened.is_empty(), "nothing connected");
    // `sftp` needs the feature in `requires`
    let bad = json!({"id": ID, "name": "SFTP", "version": "1.0.0", "permissions": {"sftp": ["a.org"]}}).to_string();
    let mut m = Manager::in_memory();
    let e = m.install_bytes_by_user(&module(&bad, &[]), None, false).unwrap_err().to_string();
    assert!(e.contains("\"sftp\" in `requires`"), "{e}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Hostile requests fail before anything connects, is sent or is written.
#[test]
fn hostile_requests_fail_before_anything_happens() {
    let root = folder("hostile");
    std::fs::write(root.join("a.txt"), b"abc").unwrap();
    let outside = std::env::temp_dir().join(format!("lcc-plugins-sftp-outside-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), b"no").unwrap();
    let o = |rest: &str| outside.join(rest).display().to_string();
    let s = server();
    let long = "x".repeat(5000);
    let bad: Vec<Value> = vec![
        json!({"method": "sftp.stat", "params": null}),
        json!({"method": "sftp.stat", "params": {"path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": 7, "path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": "", "path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": {"host": "bad host", "user": "me", "passwordSecret": "pw"}, "path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": {"host": "files.example.org", "port": 0, "user": "me", "passwordSecret": "pw"}, "path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": {"host": "files.example.org", "port": 70000, "user": "me", "passwordSecret": "pw"}, "path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": {"host": "files.example.org", "port": -1, "user": "me", "passwordSecret": "pw"}, "path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": {"host": "files.example.org", "port": 22.5, "user": "me", "passwordSecret": "pw"}, "path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": {"host": "files.example.org", "user": "", "passwordSecret": "pw"}, "path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": {"host": "files.example.org", "user": "a\nb", "passwordSecret": "pw"}, "path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": {"host": "files.example.org", "user": "me"}, "path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": {"host": "files.example.org", "user": "me", "passwordSecret": "../x"}, "path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": {"host": "files.example.org", "user": "me", "passwordSecret": "pw", "keyFile": at(&root, "a.txt")}, "path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": {"host": "files.example.org", "user": "me", "passwordSecret": "pw", "passphraseSecret": "phrase"}, "path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": {"host": "files.example.org", "user": "me", "keyFile": o("secret.txt")}, "path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": s, "path": ""}}),
        json!({"method": "sftp.stat", "params": {"server": s, "path": "/a\u{0}b"}}),
        json!({"method": "sftp.stat", "params": {"server": s, "path": long}}),
        json!({"method": "sftp.stat", "params": {"server": s, "path": 5}}),
        json!({"method": "sftp.mkdir", "params": {"server": s, "path": "/a/../b", "parents": true}}),
        json!({"method": "sftp.mkdir", "params": {"server": s, "path": "/a", "parents": "yes"}}),
        json!({"method": "sftp.upload", "params": {"server": s, "from": o("secret.txt"), "to": "/x"}}),
        json!({"method": "sftp.upload", "params": {"server": s, "from": "relative.txt", "to": "/x"}}),
        json!({"method": "sftp.download", "params": {"server": s, "from": "/x", "to": o("got.txt")}}),
        json!({"method": "sftp.download", "params": {"server": s, "from": "/x", "to": at(&root, "no/such/folder.txt")}}),
    ];
    let mut host = Fake::new();
    host.remote.lock().unwrap().files.insert("/x".into(), b"remote".to_vec());
    for chunk in bad.chunks(16) {
        let r = run(&root, trusting(&root), chunk, &mut host);
        assert_eq!(r.len(), chunk.len());
        for (req, reply) in chunk.iter().zip(&r) {
            assert!(reply.get("error").is_some(), "{req} → {reply}");
        }
    }
    assert!(!outside.join("got.txt").exists() && !root.join("no").exists());
    assert_eq!(host.remote.lock().unwrap().files.len(), 1, "nothing uploaded");
    assert!(host.opened.is_empty(), "everything is checked before connecting: {:?}", host.opened);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

/// Without a host that has SFTP (a build without the feature), every call is an error.
#[test]
fn without_sftp_in_the_host_every_call_is_an_error() {
    let root = folder("none");
    let mut m = Manager::in_memory();
    let reqs = [
        json!({"method": "sftp.hostKey", "params": {"server": {"host": "files.example.org"}}}),
        json!({"method": "sftp.stat", "params": {"server": server(), "path": "/"}}),
        json!({"method": "sftp.stat", "params": {"server": "studio", "path": "www"}}),
    ];
    m.install_bytes_by_user(&module(&manifest(&root), &reqs), Some(trusting(&root)), false).unwrap();
    struct Keeps;
    impl HostApi for Keeps {
        fn secret(&mut self, _: &lcc_plugins::SecretRequest) -> Result<Value, String> {
            Ok(json!("pw"))
        }
    }
    let _ = m.run_command(ID, "go", &json!({}), &[], &mut Keeps);
    let r: Vec<Value> = m.get(ID).unwrap().log.iter().filter_map(|l| serde_json::from_str(&l.text).ok()).collect();
    assert_eq!(r.len(), 3);
    for reply in &r {
        assert!(reply["error"].as_str().unwrap().contains("not available"), "{reply}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// The `sftp.*` method set is one table: every method in it is dispatched (never "unknown host
/// method"), and exactly the ones that change something are refused in a prepare step (which may
/// only read). Adding a method to the table covers it here without touching this test.
#[test]
fn every_sftp_method_is_dispatched_and_the_writing_ones_are_refused_in_a_prepare_step() {
    let root = folder("table");
    assert_eq!(
        Method::ALL.iter().map(|m| m.name()).collect::<Vec<_>>(),
        ["sftp.hostKey", "sftp.stat", "sftp.list", "sftp.mkdir", "sftp.rename", "sftp.remove", "sftp.upload", "sftp.download"],
        "the documented set (docs/plugins.md: SFTP)"
    );
    for m in Method::ALL {
        assert_eq!(Method::parse(m.name()), Some(*m), "{}", m.name());
    }
    assert_eq!(Method::parse("sftp."), None);
    assert_eq!(Method::parse("sftp.STAT"), None, "method names are exact");
    assert_eq!(Method::parse("sftp.stat "), None);
    assert_eq!(
        Method::ALL.iter().filter(|m| m.writes()).map(|m| m.name()).collect::<Vec<_>>(),
        ["sftp.mkdir", "sftp.rename", "sftp.remove", "sftp.upload", "sftp.download"],
        "what changes something, on the server or in a local file"
    );
    let manifest = json!({"id": ID, "name": "SFTP", "version": "1.0.0", "requires": ["sftp", "secrets", "settings"],
        "permissions": {"sftp": ["*.example.org"], "secrets": true, "fs": [{"path": root, "write": true}]},
        "commands": [{"id": "go", "label": "Go", "prepare": true, "dialog": [{"key": "b", "label": "B", "type": "bool"}]}]})
    .to_string();
    for method in Method::ALL {
        // params that name nothing: a method that is let through fails on them, never on its name
        let req = json!({"method": method.name(), "params": {}});
        let mut m = Manager::in_memory();
        m.install_bytes_by_user(&module(&manifest, &[req]), Some(grant(&root)), false).unwrap();
        let mut host = Fake::new();
        let _ = m.prepare_command(ID, "go", &[], &mut host);
        let replies: Vec<Value> = m.get(ID).unwrap().log.iter().filter_map(|l| serde_json::from_str(&l.text).ok()).collect();
        let e = replies.first().and_then(|r| r["error"].as_str()).unwrap_or_else(|| panic!("{}: {replies:?}", method.name()));
        assert!(!e.contains("unknown host method"), "{} is in the table but not dispatched: {e}", method.name());
        assert_eq!(e.contains("a prepare step can only read"), method.writes(), "{}: {e}", method.name());
        assert!(host.opened.is_empty() && host.remote.lock().unwrap().files.is_empty(), "{}: nothing reached the server", method.name());
    }
    let _ = std::fs::remove_dir_all(&root);
}
