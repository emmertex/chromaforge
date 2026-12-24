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
use lcc_plugins::{Begun, Group, HostApi, Limits, Manager, Permissions, Request};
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
    /// Sizes `stat` claims for a file, whatever it has (a lying or growing server).
    size_lies: BTreeMap<String, u64>,
    /// Entries `list` adds to every folder (a hostile server's names).
    extra_names: Vec<String>,
    /// Every path `stat` was asked about.
    stats: Vec<String>,
    /// `upload` answers one byte fewer than it took (a file that changed on the way).
    short_upload: bool,
    /// A local file that `upload` appends to before it reads (a file still being written).
    grows: Option<PathBuf>,
    /// How long each tick of a transfer waits before it is called (a slow server).
    slow: std::time::Duration,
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
        let mut r = self.0.lock().unwrap();
        let p = norm(path);
        r.stats.push(p.clone());
        if p == "/" || r.dirs.contains(&p) {
            return Ok(Some(SftpStat { dir: true, size: 0, mtime: Some(1) }));
        }
        let lie = r.size_lies.get(&p).copied();
        Ok(r.files.get(&p).map(|f| SftpStat { dir: false, size: lie.unwrap_or(f.len() as u64), mtime: Some(2) }))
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
        out.extend(r.extra_names.iter().map(|n| SftpEntry { name: n.clone(), stat: SftpStat { dir: false, size: 0, mtime: None } }));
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
        if let Some(path) = self.0.lock().unwrap().grows.take() {
            let mut file = std::fs::OpenOptions::new().append(true).open(path).map_err(|e| e.to_string())?;
            file.write_all(b"written after it was opened").map_err(|e| e.to_string())?;
        }
        let (slow, short) = {
            let r = self.0.lock().unwrap();
            (r.slow, r.short_upload)
        };
        loop {
            std::thread::sleep(slow);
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
        Ok(if short { n - 1 } else { n })
    }
    fn download(&mut self, from: &str, to: &mut dyn Write, tick: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        let data = self.0.lock().unwrap().files.get(&norm(from)).cloned().ok_or("no such file")?;
        let slow = self.0.lock().unwrap().slow;
        for (i, c) in data.chunks(4).enumerate() {
            std::thread::sleep(slow);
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
    /// The record the user saves again after this many lookups.
    resaved: Option<(usize, SavedServer)>,
    /// What `sftp_open` fails with (the server's own words), instead of connecting.
    open_fails: Option<String>,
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
            resaved: None,
            open_fails: None,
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
        if let Some(e) = &self.open_fails {
            return Err(SftpOpenError::Failed(e.clone()));
        }
        if !target.pins.contains(&key()) {
            return Err(SftpOpenError::HostKey { fingerprint: key() });
        }
        self.opened.push(target.clone());
        Ok(Box::new(Conn(self.remote.clone())))
    }
    fn sftp_server(&mut self, name: &str, login: bool) -> Result<SavedServer, String> {
        self.lookups.push((name.to_string(), login));
        let looked = self.lookups.len();
        if self.resaved.as_ref().is_some_and(|(after, _)| looked > *after)
            && let Some((_, record)) = self.resaved.take()
        {
            self.saved = record;
        }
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
    let ended = m.run_command(ID, "go", &json!({}), &[], host);
    let replies: Vec<Value> = m.get(ID).unwrap().log.iter().filter_map(|l| serde_json::from_str(&l.text).ok()).collect();
    assert!(replies.len() == requests.len() || ended.is_err(), "{} replies to {} requests: {replies:?}", replies.len(), requests.len());
    if replies.len() < requests.len() {
        eprintln!("the command ended after {} of {} replies: {ended:?}", replies.len(), requests.len());
    }
    replies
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

/// Hostile requests fail before anything connects, is sent or is written, each for its own reason
/// (a request that failed for another one would hide that its own check is gone).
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
    let with = |server: Value| json!({"method": "sftp.stat", "params": {"server": server, "path": "/"}});
    let port = |p: Value| with(json!({"host": "files.example.org", "port": p, "user": "me", "passwordSecret": "pw"}));
    let bad: Vec<(Value, &str)> = vec![
        (json!({"method": "sftp.stat", "params": null}), "params must be an object"),
        (json!({"method": "sftp.stat", "params": {"path": "/"}}), "missing `server`"),
        (json!({"method": "sftp.stat", "params": {"server": 7, "path": "/"}}), "missing `server`"),
        (json!({"method": "sftp.stat", "params": {"server": "", "path": "/"}}), "must name a saved upload server (1-128 characters)"),
        (with(json!({"host": "bad host", "user": "me", "passwordSecret": "pw"})), "bad `host`"),
        (port(json!(0)), "`port` must be 1-65535"),
        (port(json!(70000)), "`port` must be 1-65535"),
        (port(json!(-1)), "`port` must be 1-65535"),
        (port(json!(22.5)), "`port` must be 1-65535"),
        (port(json!("22")), "`port` must be 1-65535"),
        (with(json!({"host": "files.example.org", "user": "", "passwordSecret": "pw"})), "`user` must be a user name"),
        (with(json!({"host": "files.example.org", "user": "a\nb", "passwordSecret": "pw"})), "`user` must be a user name"),
        (with(json!({"host": "files.example.org", "user": "me"})), "needs `passwordSecret` or `keyFile`"),
        (with(json!({"host": "files.example.org", "user": "me", "passwordSecret": "../x"})), "must name one of the plug-in's secrets"),
        (with(json!({"host": "files.example.org", "user": "me", "passwordSecret": "pw", "keyFile": at(&root, "a.txt")})), "not both"),
        (
            with(json!({"host": "files.example.org", "user": "me", "passwordSecret": "pw", "passphraseSecret": "phrase"})),
            "`passphraseSecret` goes with `keyFile`",
        ),
        (with(json!({"host": "files.example.org", "user": "me", "keyFile": o("secret.txt")})), "not inside a folder this plug-in may read"),
        (json!({"method": "sftp.stat", "params": {"server": s, "path": ""}}), "`path` must be a remote path"),
        (json!({"method": "sftp.stat", "params": {"server": s, "path": "/a\u{0}b"}}), "`path` must be a remote path"),
        (json!({"method": "sftp.stat", "params": {"server": s, "path": long}}), "`path` must be a remote path"),
        (json!({"method": "sftp.stat", "params": {"server": s, "path": 5}}), "`path` must be a remote path"),
        (json!({"method": "sftp.mkdir", "params": {"server": s, "path": "/a/../b", "parents": true}}), "`..` with `parents`"),
        (json!({"method": "sftp.mkdir", "params": {"server": s, "path": "/a", "parents": "yes"}}), "`parents` must be true or false"),
        (json!({"method": "sftp.upload", "params": {"server": s, "from": o("secret.txt"), "to": "/x"}}), "not inside a folder this plug-in may read"),
        (json!({"method": "sftp.upload", "params": {"server": s, "from": "relative.txt", "to": "/x"}}), "must be an absolute path"),
        (json!({"method": "sftp.download", "params": {"server": s, "from": "/x", "to": o("got.txt")}}), "not inside a folder this plug-in may write"),
        (
            json!({"method": "sftp.download", "params": {"server": s, "from": "/x", "to": at(&root, "no/such/folder.txt")}}),
            "its folder doesn't exist",
        ),
    ];
    let mut host = Fake::new();
    host.remote.lock().unwrap().files.insert("/x".into(), b"remote".to_vec());
    let mut wrong = Vec::new();
    for chunk in bad.chunks(16) {
        let requests: Vec<Value> = chunk.iter().map(|(req, _)| req.clone()).collect();
        let r = run(&root, trusting(&root), &requests, &mut host);
        assert_eq!(r.len(), chunk.len());
        for ((req, want), reply) in chunk.iter().zip(&r) {
            if !err(reply).contains(want) {
                wrong.push(format!("{req}\n    wanted {want:?}, got {reply}"));
            }
        }
    }
    assert!(wrong.is_empty(), "failed for another reason:\n{}", wrong.join("\n"));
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

fn err(reply: &Value) -> &str {
    reply["error"].as_str().unwrap_or("")
}

/// A saved server "Studio" with folder `path` on a fake whose folders `dirs` exist.
fn studio(path: &str, dirs: &[&str]) -> Fake {
    let mut host = Fake::new();
    host.saved.path = path.into();
    host.remote.lock().unwrap().dirs.extend(dirs.iter().map(|d| d.to_string()));
    host
}

fn stat_of(server: &str, path: &str) -> Value {
    json!({"method": "sftp.stat", "params": {"server": server, "path": path}})
}

/// A private key file larger than `MAX_KEY_FILE` (64 KiB) is refused unread; one of exactly that size is read.
#[test]
fn a_key_file_is_read_up_to_64_kib_and_no_further() {
    let root = folder("keycap");
    let text = |n: usize| format!("-----BEGIN OPENSSH PRIVATE KEY-----\n{}", "x".repeat(n - 36));
    std::fs::write(root.join("at"), text(65536)).unwrap();
    std::fs::write(root.join("over"), text(65537)).unwrap();
    let with = |f: &str| json!({"host": "files.example.org", "user": "me", "keyFile": at(&root, f)});
    let mut host = Fake::new();
    let r = run(&root, trusting(&root), &[stat_of_server(&with("at")), stat_of_server(&with("over"))], &mut host);
    assert_eq!(r[0]["ok"]["dir"], true, "{r:?}");
    assert!(err(&r[1]).contains("larger than 65536 bytes"), "{r:?}");
    assert_eq!(host.opened.len(), 1, "only the one within the cap was used to log in");
    let _ = std::fs::remove_dir_all(&root);
}

fn stat_of_server(server: &Value) -> Value {
    json!({"method": "sftp.stat", "params": {"server": server, "path": "/"}})
}

/// `sftp.mkdir {parents}` makes at most 64 folders (a path of 64 parts passes, 65 doesn't), counting
/// neither `.` nor doubled slashes, and nothing is made by the refused one.
#[test]
fn mkdir_with_parents_goes_64_deep_and_no_deeper() {
    let root = folder("depth");
    let s = server();
    let deep = |n: usize| format!("/{}", vec!["d"; n].join("/"));
    let mut host = Fake::new();
    let r = run(
        &root,
        trusting(&root),
        &[
            json!({"method": "sftp.mkdir", "params": {"server": s, "path": deep(64), "parents": true}}),
            json!({"method": "sftp.mkdir", "params": {"server": s, "path": format!("{}/e", deep(64)), "parents": true}}),
            json!({"method": "sftp.mkdir", "params": {"server": s, "path": format!("/./x//{}", vec!["y"; 63].join("//./")), "parents": true}}),
            json!({"method": "sftp.mkdir", "params": {"server": s, "path": format!("/x/{}", vec!["y"; 64].join("/")), "parents": true}}),
        ],
        &mut host,
    );
    assert_eq!(r[0], json!({"ok": null}), "{r:?}");
    assert!(err(&r[1]).contains("at most 64 folders deep"), "{r:?}");
    assert_eq!(r[2], json!({"ok": null}), "`.` and empty parts don't count: {r:?}");
    assert!(err(&r[3]).contains("at most 64 folders deep"), "{r:?}");
    let dirs = host.remote.lock().unwrap().dirs.clone();
    assert!(dirs.contains(&deep(64)) && !dirs.contains(&format!("{}/e", deep(64))), "the refused one made nothing");
    assert!(!dirs.contains(&format!("/x/{}", vec!["y"; 64].join("/"))), "the 65 folders deep one made nothing");
    let _ = std::fs::remove_dir_all(&root);
}

/// A remote path is 1-4096 bytes without NUL or line breaks; a user name 1-256 characters.
#[test]
fn remote_paths_and_user_names_are_cut_at_their_limits() {
    let root = folder("limits");
    let s = server();
    let path = |n: usize| format!("/{}", "a".repeat(n - 1));
    let user = |n: usize| json!({"host": "files.example.org", "user": "u".repeat(n), "passwordSecret": "pw"});
    let at_path = |p: String| json!({"method": "sftp.stat", "params": {"server": s, "path": p}});
    let mut host = Fake::new();
    let r = run(
        &root,
        trusting(&root),
        &[
            at_path(path(4095)),
            at_path(path(4096)),
            at_path(path(4097)),
            at_path("/a\nb".into()),
            at_path("/a\rb".into()),
            at_path("/a\u{0}b".into()),
            stat_of_server(&user(256)),
            stat_of_server(&user(257)),
        ],
        &mut host,
    );
    assert_eq!((r[0].get("error"), r[1].get("error")), (None, None), "4095 and 4096 bytes pass: {r:?}");
    for (i, what) in [(2, "4097 bytes"), (3, "a line feed"), (4, "a carriage return"), (5, "NUL")] {
        assert!(err(&r[i]).contains("must be a remote path (1-4096 bytes"), "{what}: {r:?}");
    }
    assert_eq!(r[6].get("error"), None, "256 characters: {r:?}");
    assert!(err(&r[7]).contains("must be a user name (1-256 characters)"), "257 characters: {r:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// One call keeps at most 4 connections open: a fifth login closes the oldest (its next use
/// connects again), one that is still open is reused.
#[test]
fn a_call_keeps_four_connections_and_closes_the_oldest() {
    let root = folder("evict");
    let login = |n: u32| json!({"host": "files.example.org", "user": format!("u{n}"), "passwordSecret": "pw"});
    let mut host = Fake::new();
    let reqs: Vec<Value> = [1, 2, 3, 4, 5, 5, 4, 1, 5].iter().map(|n| stat_of_server(&login(*n))).collect();
    let r = run(&root, trusting(&root), &reqs, &mut host);
    assert!(r.iter().all(|x| x.get("error").is_none()), "{r:?}");
    let users: Vec<&str> = host.opened.iter().map(|t| t.user.as_str()).collect();
    // u1..u4 open; u5 closes u1; u5 and u4 are reused; u1 connects again (closing u2); u5 is still open
    assert_eq!(users, ["u1", "u2", "u3", "u4", "u5", "u1"], "{users:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A saved server's folder: what is inside it and what isn't, for each way of writing the folder
/// and the path (trailing or doubled slashes, `/`, a relative folder, the folder itself).
#[test]
fn the_folder_of_a_saved_server_confines_every_way_it_is_written() {
    let root = folder("confine");
    let inside = |r: &Value| r.get("error").is_none();
    let outside = |r: &Value| err(r).contains("outside the saved server's folder");
    // (folder, path, inside the folder?)
    let cases: &[(&str, &str, bool)] = &[
        ("/srv/www", "/srv/www", true),
        ("/srv/www", "/srv/www/", true),
        ("/srv/www", "/srv/www/a", true),
        ("/srv/www", "/srv/www//a", true),
        ("/srv/www", "/srv//www/a", false),
        ("/srv/www", "/srv/wwwx", false),
        ("/srv/www", "/srv", false),
        ("/srv/www", "/", false),
        ("/srv/www", "a/b", true),
        ("/srv/www", "./a", true),
        ("/srv/www/", "/srv/www/a", true),
        ("/srv/www/", "/srv/www", true),
        ("/srv/www/", "a", true),
        ("/srv/www/", "/srv/wwwx", false),
        ("/", "/anything/at/all", true),
        ("/", "a", true),
        ("/", "a/../b", false),
        ("srv/www", "a", true),
        ("srv/www", "/srv/www/a", false),
        ("srv/www", "/a", false),
        ("/srv/www", "a/../../etc", false),
        ("/srv/www", "a\\..\\..\\etc", false),
        ("/srv/www", "..\\etc", false),
        ("/srv/www", "a\\b", true),
    ];
    for (folder_path, path, want_inside) in cases {
        let mut host = studio(folder_path, &[]);
        let r = run(&root, lending(&root), &[stat_of("studio", path)], &mut host);
        let got = if inside(&r[0]) {
            "inside"
        } else if outside(&r[0]) {
            "outside"
        } else {
            "another error"
        };
        assert_eq!(got, if *want_inside { "inside" } else { "outside" }, "folder {folder_path:?}, path {path:?}: {r:?}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A plug-in never removes nor renames the folder the user saved for the server; the folders
/// below it are its own; `mkdir {parents}` never stats nor makes a folder above it.
#[test]
fn the_saved_folder_itself_stays_and_nothing_above_it_is_touched() {
    let root = folder("savedroot");
    let mut host = studio("/srv/www", &["/srv", "/srv/www", "/srv/www/sub", "/srv/www/other"]);
    let r = run(
        &root,
        lending(&root),
        &[
            json!({"method": "sftp.remove", "params": {"server": "studio", "path": "/srv/www"}}),
            json!({"method": "sftp.remove", "params": {"server": "studio", "path": "/srv/www/"}}),
            json!({"method": "sftp.remove", "params": {"server": "studio", "path": "."}}),
            json!({"method": "sftp.rename", "params": {"server": "studio", "from": "/srv/www", "to": "/srv/www/moved"}}),
            json!({"method": "sftp.remove", "params": {"server": "studio", "path": "sub"}}),
            json!({"method": "sftp.mkdir", "params": {"server": "studio", "path": "a/b", "parents": true}}),
        ],
        &mut host,
    );
    for i in 0..4 {
        assert!(err(&r[i]).contains("the saved server's folder itself stays as it is"), "{i}: {r:?}");
    }
    assert_eq!(r[4], json!({"ok": null}), "a folder below it is the plug-in's: {r:?}");
    assert_eq!(r[5], json!({"ok": null}), "{r:?}");
    let remote = host.remote.lock().unwrap();
    assert!(remote.dirs.contains("/srv/www") && !remote.dirs.contains("/srv/www/sub") && remote.dirs.contains("/srv/www/a/b"), "{:?}", remote.dirs);
    assert!(!remote.stats.iter().any(|p| p == "/srv" || p == "/"), "nothing above the saved folder was looked at: {:?}", remote.stats);
    drop(remote);

    // a folder that doesn't exist yet is made, still without a look above it
    let mut host = studio("/srv/www", &["/srv"]);
    let r = run(&root, lending(&root), &[json!({"method": "sftp.mkdir", "params": {"server": "studio", "path": "a", "parents": true}})], &mut host);
    assert_eq!(r[0], json!({"ok": null}), "{r:?}");
    let remote = host.remote.lock().unwrap();
    assert!(remote.dirs.contains("/srv/www/a"), "{:?}", remote.dirs);
    assert!(!remote.stats.iter().any(|p| p == "/srv"), "{:?}", remote.stats);
    drop(remote);
    // ... and one whose parent doesn't exist can't be made (never by making the parent too)
    let mut host = studio("/srv/www", &[]);
    let r = run(&root, lending(&root), &[json!({"method": "sftp.mkdir", "params": {"server": "studio", "path": "a", "parents": true}})], &mut host);
    assert!(r[0].get("error").is_some(), "{r:?}");
    assert!(!host.remote.lock().unwrap().dirs.contains("/srv"), "nothing above the saved folder was made");
    let _ = std::fs::remove_dir_all(&root);
}

/// A saved server's folder that isn't a usable remote path is refused; a path that is too long with
/// the folder in front of it too.
#[test]
fn a_saved_folder_and_the_path_after_it_stay_within_the_remote_path_limit() {
    let root = folder("savedlen");
    let mut host = studio(&format!("/{}", "f".repeat(5000)), &[]);
    let r = run(&root, lending(&root), &[stat_of("studio", "a")], &mut host);
    assert!(err(&r[0]).contains("has a folder that isn't a remote path"), "{r:?}");
    let mut host = studio("/srv\nwww", &[]);
    let r = run(&root, lending(&root), &[stat_of("studio", "a")], &mut host);
    assert!(err(&r[0]).contains("has a folder that isn't a remote path"), "{r:?}");
    assert!(host.opened.is_empty());
    // 10 + 1 + 4085 = 4096 passes, one more doesn't
    let base = format!("/{}", "f".repeat(9));
    let mut host = studio(&base, &[]);
    let fits = "p".repeat(4096 - base.len() - 1);
    let r = run(&root, lending(&root), &[stat_of("studio", &fits), stat_of("studio", &format!("{fits}p"))], &mut host);
    assert!(r[0].get("error").is_none(), "{r:?}");
    assert!(err(&r[1]).contains("longer than 4096 bytes"), "{r:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A download is the file the server said it has: more bytes than that stop the stream, fewer fail,
/// and either way nothing is left at `to` (nor a temporary file beside it).
#[test]
fn a_download_that_is_not_the_size_the_server_said_leaves_nothing() {
    let root = folder("dlsize");
    let s = server();
    let mut host = Fake::new();
    {
        let mut remote = host.remote.lock().unwrap();
        remote.files.insert("/more".into(), b"0123456789abcdef".to_vec());
        remote.files.insert("/less".into(), b"0123456789abcdef".to_vec());
        remote.files.insert("/same".into(), b"0123456789abcdef".to_vec());
        remote.size_lies.insert("/more".into(), 3);
        remote.size_lies.insert("/less".into(), 20);
    }
    let dl = |from: &str, to: &str| json!({"method": "sftp.download", "params": {"server": s, "from": from, "to": at(&root, to)}});
    let r = run(&root, trusting(&root), &[dl("/more", "more.bin"), dl("/less", "less.bin"), dl("/same", "same.bin")], &mut host);
    assert!(err(&r[0]).contains("more bytes came than the server said"), "{r:?}");
    assert!(err(&r[1]).contains("16 bytes came, but the server said the file has 20"), "{r:?}");
    assert_eq!(r[2], json!({"ok": {"size": 16}}), "{r:?}");
    let mut names: Vec<String> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, ["same.bin"], "nothing of the two failed ones is left, not even a temporary file");
    let _ = std::fs::remove_dir_all(&root);
}

/// An upload that took fewer bytes than the file had when it was opened says so.
#[test]
fn an_upload_that_took_fewer_bytes_than_the_file_had_says_so() {
    let root = folder("upshort");
    std::fs::write(root.join("p.jpg"), b"0123456789abcdef").unwrap();
    let mut host = Fake::new();
    host.remote.lock().unwrap().short_upload = true;
    let r = run(
        &root,
        trusting(&root),
        &[json!({"method": "sftp.upload", "params": {"server": server(), "from": at(&root, "p.jpg"), "to": "/p.jpg"}})],
        &mut host,
    );
    assert!(err(&r[0]).contains("changed while it was sent (15 of 16 bytes went)"), "{r:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A file that grew after it was opened is cut at the size it had: the server gets no more than that.
#[test]
fn an_upload_of_a_growing_file_sends_the_size_it_had_when_opened() {
    let root = folder("upgrow");
    std::fs::write(root.join("p.jpg"), b"0123456789abcdef").unwrap();
    let mut host = Fake::new();
    host.remote.lock().unwrap().grows = Some(root.join("p.jpg"));
    let r = run(
        &root,
        trusting(&root),
        &[json!({"method": "sftp.upload", "params": {"server": server(), "from": at(&root, "p.jpg"), "to": "/p.jpg"}})],
        &mut host,
    );
    assert_eq!(r[0], json!({"ok": {"size": 16}}), "{r:?}");
    assert_eq!(host.remote.lock().unwrap().files.get("/p.jpg").map(Vec::as_slice), Some(&b"0123456789abcdef"[..]));
    assert!(std::fs::metadata(root.join("p.jpg")).unwrap().len() > 16, "it did grow");
    let _ = std::fs::remove_dir_all(&root);
}

/// A saved server given another host key between two requests is not served on the connection that
/// was opened under the old one.
#[test]
fn a_saved_server_pinned_again_gets_a_new_connection() {
    let root = folder("repin");
    let mut host = Fake::new();
    let mut again = Fake::new().saved;
    again.pin = other_key();
    host.resaved = Some((2, again));
    let r = run(&root, lending(&root), &[stat_of("studio", "/srv/www"), stat_of("studio", "/srv/www")], &mut host);
    assert!(r[0].get("error").is_none(), "{r:?}");
    assert!(r[1].get("error").is_some(), "the new pin doesn't match the server's key: {r:?}");
    assert_eq!(host.opened.len(), 1, "{:?}", host.opened);
    let _ = std::fs::remove_dir_all(&root);
}

/// A saved server's key passphrase is hidden like its password.
#[test]
fn the_servers_words_in_an_error_hide_the_saved_key_passphrase() {
    let root = folder("phrasetext");
    let mut host = Fake::new();
    host.saved.login = Some(SftpLogin::Key { pem: "-----BEGIN KEY-----".into(), passphrase: Some("saved-passphrase".into()) });
    host.open_fails = Some("denied for saved-passphrase".into());
    let r = run(&root, lending(&root), &[stat_of("studio", "/srv/www")], &mut host);
    let e = err(&r[0]);
    assert!(e.contains("denied for"), "{e}");
    assert!(!e.contains("saved-passphrase"), "{e}");
    let _ = std::fs::remove_dir_all(&root);
}

/// What a server writes in an error is one line of bounded length by the time a plug-in has it,
/// and a saved server's password in it is hidden from the plug-in's log.
#[test]
fn the_servers_words_in_an_error_are_short_one_line_and_hide_the_saved_password() {
    let root = folder("servertext");
    let mut host = Fake::new();
    host.open_fails = Some(format!("denied\nfor saved-password\r\n{}", "x".repeat(2000)));
    let r = run(&root, lending(&root), &[stat_of("studio", "/srv/www")], &mut host);
    let e = err(&r[0]);
    assert!(e.contains("denied for"), "{e}");
    assert!(!e.contains('\n') && !e.contains('\r') && e.chars().count() < 700 && e.ends_with('…'), "{} chars: {e}", e.chars().count());
    assert!(!e.contains("saved-password"), "the plug-in's log hides the saved login: {e}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A folder listing whose names aren't file names (a hostile server) is refused whole.
#[test]
fn a_listing_with_names_that_are_paths_is_refused() {
    let root = folder("names");
    let s = server();
    for bad in ["a/b", "..", ".", "", "x\0y", "/etc/passwd"] {
        let mut host = Fake::new();
        host.remote.lock().unwrap().extra_names.push(bad.to_string());
        host.remote.lock().unwrap().files.insert("/ok.txt".into(), vec![]);
        let r = run(&root, trusting(&root), &[json!({"method": "sftp.list", "params": {"server": s, "path": "/"}})], &mut host);
        assert!(err(&r[0]).contains("which is not a file name"), "{bad:?}: {r:?}");
    }
    // names a file may have, on a server that allows them
    let mut host = Fake::new();
    host.remote.lock().unwrap().extra_names.extend(["a b".to_string(), "x\ny".to_string(), "back\\slash".to_string(), "..x".to_string()]);
    let r = run(&root, trusting(&root), &[json!({"method": "sftp.list", "params": {"server": s, "path": "/"}})], &mut host);
    assert_eq!(r[0]["ok"].as_array().map(Vec::len), Some(4), "{r:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A saved server saved again while a call runs: a login read for the new record never goes with the
/// old record's user, folder or pin, and a connection opened for the old one isn't used for the new.
#[test]
fn a_saved_server_saved_again_during_a_call_is_never_mixed_with_the_old_record() {
    let root = folder("resave");
    let again = |f: &dyn Fn(&mut SavedServer)| {
        let mut s = Fake::new().saved;
        f(&mut s);
        s
    };
    // saved again between the two reads of one call
    let mut host = Fake::new();
    host.resaved = Some((1, again(&|s| s.user = "someone-else".into())));
    let r = run(&root, lending(&root), &[stat_of("studio", "/srv/www")], &mut host);
    assert!(err(&r[0]).contains("changed while the call ran"), "{r:?}");
    assert!(host.opened.is_empty(), "no login went anywhere");
    for f in [
        (&|s: &mut SavedServer| s.path = "/other".into()) as &dyn Fn(&mut SavedServer),
        &|s: &mut SavedServer| s.pin = other_key(),
        &|s: &mut SavedServer| s.port = 2223,
        &|s: &mut SavedServer| s.host = "nas.example.org".into(),
    ] {
        let mut host = Fake::new();
        host.resaved = Some((1, again(f)));
        let r = run(&root, lending(&root), &[stat_of("studio", "/srv/www")], &mut host);
        assert!(err(&r[0]).contains("changed while the call ran") || err(&r[0]).contains("outside"), "{r:?}");
        assert!(host.opened.is_empty(), "{:?}", host.opened);
    }
    // saved again between two calls: the second connects as the new record
    let mut host = Fake::new();
    host.resaved = Some((2, again(&|s| s.user = "someone-else".into())));
    let r = run(&root, lending(&root), &[stat_of("studio", "/srv/www"), stat_of("studio", "/srv/www")], &mut host);
    assert!(r.iter().all(|x| x.get("error").is_none()), "{r:?}");
    let users: Vec<&str> = host.opened.iter().map(|t| t.user.as_str()).collect();
    assert_eq!(users, ["studio", "someone-else"], "{users:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Two logins that read the same when their parts are glued with `@`, `:` and `|` are two
/// connections.
#[test]
fn logins_that_differ_only_where_their_parts_join_are_not_one_connection() {
    let root = folder("collide");
    let mut grant = trusting(&root);
    grant.host_keys.push(format!("a.example.org:22 {}", key()));
    grant.host_keys.push(format!("b.example.org:22 {}", key()));
    let one = json!({"host": "b.example.org", "user": "u@a.example.org:22|q", "path": "r", "passwordSecret": "pw"});
    let two = json!({"host": "a.example.org", "user": "u", "path": "q@b.example.org:22|r", "passwordSecret": "pw"});
    let mut host = Fake::new();
    let r = run(&root, grant, &[stat_of_server(&one), stat_of_server(&two)], &mut host);
    assert!(r.iter().all(|x| x.get("error").is_none()), "{r:?}");
    let hosts: Vec<&str> = host.opened.iter().map(|t| t.host.as_str()).collect();
    assert_eq!(hosts, ["b.example.org", "a.example.org"], "the second login got its own connection");
    let _ = std::fs::remove_dir_all(&root);
}

/// A job command running `requests`, with the same permissions as [`manifest`].
fn job_manifest(root: &Path) -> String {
    json!({"id": ID, "name": "SFTP", "version": "1.0.0", "requires": ["sftp", "secrets", "jobs"],
        "permissions": {"sftp": ["*.example.org", "127.0.0.1"], "secrets": true, "fs": [{"path": root, "write": true}]},
        "commands": [{"id": "go", "label": "Go", "job": true}]})
    .to_string()
}

/// Records what a job reported; cancelled from its first progress report on when `cancel` is set.
#[derive(Default)]
struct Rec {
    events: std::cell::RefCell<Vec<String>>,
    cancel: bool,
}

impl lcc_plugins::JobReporter for Rec {
    fn progress(&self, done: u64, total: u64, unit: lcc_plugins::JobUnit) {
        self.events.borrow_mut().push(format!("progress {done}/{total} {unit:?}"));
    }
    fn detail(&self, _: &str) {}
    fn item_done(&self) {}
    fn item_failed(&self, _: &str) {}
    fn cancelled(&self) -> bool {
        self.cancel && !self.events.borrow().is_empty()
    }
}

/// Stops a call (outside a job) from its `at`-th look on: the app quitting.
struct HaltAt {
    looks: std::cell::Cell<u32>,
    at: u32,
}

impl lcc_plugins::JobReporter for HaltAt {
    fn progress(&self, _: u64, _: u64, _: lcc_plugins::JobUnit) {}
    fn detail(&self, _: &str) {}
    fn item_done(&self) {}
    fn item_failed(&self, _: &str) {}
    fn cancelled(&self) -> bool {
        self.looks.set(self.looks.get() + 1);
        self.looks.get() >= self.at
    }
    fn shutting_down(&self) -> bool {
        true
    }
}

fn transfers(root: &Path) -> [Value; 2] {
    [
        json!({"method": "sftp.upload", "params": {"server": server(), "from": at(root, "p.jpg"), "to": "/up.jpg"}}),
        json!({"method": "sftp.download", "params": {"server": server(), "from": "/down.jpg", "to": at(root, "got.jpg")}}),
    ]
}

fn transfer_files(root: &Path, host: &Fake) {
    std::fs::write(root.join("p.jpg"), b"0123456789abcdef").unwrap();
    host.remote.lock().unwrap().files.insert("/down.jpg".into(), b"0123456789abcdef".to_vec());
}

/// In a job a transfer's bytes go to the job's row and the transfer doesn't use up the call's budget;
/// a cancel stops it, and then nothing is left at either end.
#[test]
fn in_a_job_a_transfer_reports_its_bytes_and_a_cancel_stops_it() {
    let root = folder("jobxfer");
    let begin = |m: &mut Manager, host: &mut Fake| {
        let Begun::Call(call) = m.begin_command(ID, "go", &json!({}), &[], &Value::Null, host).unwrap() else { panic!("no call") };
        assert!(call.is_job());
        call
    };
    // watched: the row shows the bytes of each (the first report is at once, then one every COPY_TICK)
    let mut host = Fake::new();
    transfer_files(&root, &host);
    let mut m = Manager::in_memory();
    m.set_limits(Limits { wall_time_ms: 150, ..Limits::default() });
    m.install_bytes_by_user(&module(&job_manifest(&root), &transfers(&root)), Some(trusting(&root)), false).unwrap();
    host.remote.lock().unwrap().slow = std::time::Duration::from_millis(60);
    let rep = Rec::default();
    let mut call = begin(&mut m, &mut host);
    let outcome = call.run_with(&mut host, &rep);
    m.end(*call, Some(outcome)).unwrap();
    let events = rep.events.borrow().clone();
    assert_eq!(events.iter().filter(|e| e.ends_with("/16 Bytes")).count(), events.len(), "bytes of a 16-byte file: {events:?}");
    assert!(events.first().is_some_and(|e| e == "progress 0/16 Bytes"), "{events:?}");
    assert!(events.len() >= 2, "both transfers reported: {events:?}");
    assert!(host.remote.lock().unwrap().files.contains_key("/up.jpg"), "past the 150 ms budget, a job's transfer goes on");
    assert_eq!(std::fs::read(root.join("got.jpg")).unwrap(), b"0123456789abcdef");
    std::fs::remove_file(root.join("got.jpg")).unwrap();
    host.remote.lock().unwrap().files.remove("/up.jpg");

    // cancelled as soon as it reports: both calls fail "cancelled" and leave nothing
    let rep = Rec { cancel: true, ..Rec::default() };
    host.remote.lock().unwrap().slow = std::time::Duration::ZERO;
    let mut call = begin(&mut m, &mut host);
    let outcome = call.run_with(&mut host, &rep);
    let _ = m.end(*call, Some(outcome));
    let logged: Vec<Value> = m.get(ID).unwrap().log.iter().filter_map(|l| serde_json::from_str(&l.text).ok()).collect();
    let cancelled: Vec<&Value> = logged.iter().filter(|r| err(r).contains("cancelled")).collect();
    assert!(!cancelled.is_empty(), "the transfer in flight failed as cancelled: {logged:?}");
    assert!(!host.remote.lock().unwrap().files.contains_key("/up.jpg"), "nothing was put on the server");
    assert!(!root.join("got.jpg").exists(), "nothing was saved");
    let _ = std::fs::remove_dir_all(&root);
}

/// Outside a job a transfer ends when the call's budget runs out (nothing is left), and one in a call
/// the app stops (quitting) ends too, saying why.
#[test]
fn outside_a_job_a_transfer_stops_with_the_calls_budget_or_when_the_app_stops_it() {
    let root = folder("budgetxfer");
    // the budget: the server is slower than it
    for (i, req) in transfers(&root).into_iter().enumerate() {
        let mut host = Fake::new();
        transfer_files(&root, &host);
        host.remote.lock().unwrap().slow = std::time::Duration::from_millis(400);
        let mut m = Manager::in_memory();
        m.set_limits(Limits { wall_time_ms: 200, ..Limits::default() });
        m.install_bytes_by_user(&module(&manifest(&root), &[req]), Some(trusting(&root)), false).unwrap();
        let r = m.run_command(ID, "go", &json!({}), &[], &mut host);
        assert!(r.unwrap_err().to_string().contains("time budget"), "{i}");
        assert!(!host.remote.lock().unwrap().files.contains_key("/up.jpg"), "{i}: nothing was put on the server");
        assert!(!root.join("got.jpg").exists(), "{i}: nothing was saved");
    }
    // the app stops the call during the transfer (its looks: before the call, then each tick)
    for (i, req) in transfers(&root).into_iter().enumerate() {
        let mut host = Fake::new();
        transfer_files(&root, &host);
        let mut m = Manager::in_memory();
        m.install_bytes_by_user(&module(&manifest(&root), &[req]), Some(trusting(&root)), false).unwrap();
        let Begun::Call(mut call) = m.begin_command(ID, "go", &json!({}), &[], &Value::Null, &mut host).unwrap() else { panic!("no call") };
        let halt = HaltAt { looks: Default::default(), at: 2 };
        let outcome = call.run_stoppable(&mut host, &halt);
        let _ = m.end(*call, Some(outcome));
        let logged: Vec<Value> = m.get(ID).unwrap().log.iter().filter_map(|l| serde_json::from_str(&l.text).ok()).collect();
        assert!(err(&logged[0]).ends_with(": shutting down"), "{i}: {logged:?}");
        assert!(!host.remote.lock().unwrap().files.contains_key("/up.jpg"), "{i}");
        assert!(!root.join("got.jpg").exists(), "{i}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// What every [`SftpConn`] does (the trait's documentation, as checks). Only the fake of these tests
/// is held to it: the real connections need a server and have no run of these checks.
fn conn_contract(conn: &mut dyn SftpConn, dir: &str) {
    let p = |name: &str| format!("{dir}/{name}");
    assert_eq!(conn.stat(&p("missing")).unwrap(), None, "a path with nothing at it is not an error");
    conn.mkdir(&p("sub")).unwrap();
    assert!(conn.mkdir(&p("sub")).is_err(), "making a folder that is there fails");
    assert_eq!(conn.stat(&p("sub")).unwrap().map(|s| s.dir), Some(true));
    let mut sent = |n: &str, data: &[u8], overwrite: bool| conn.upload(&mut std::io::Cursor::new(data.to_vec()), &p(n), overwrite, &mut |_| true);
    assert_eq!(sent("b.txt", b"bb", false), Ok(2), "an upload answers the bytes it sent");
    assert!(sent("b.txt", b"x", false).is_err(), "nothing at the name is replaced without `overwrite`");
    assert_eq!(sent("b.txt", b"bbb", true), Ok(3));
    assert_eq!(sent("a.txt", b"a", false), Ok(1));
    assert_eq!(sent("c.txt", b"c", false), Ok(1));
    assert_eq!(conn.stat(&p("b.txt")).unwrap().map(|s| (s.dir, s.size)), Some((false, 3)));
    let names = |conn: &mut dyn SftpConn, max: usize| conn.list(dir, max).unwrap().into_iter().map(|e| e.name).collect::<Vec<_>>();
    assert_eq!(names(conn, 100), ["a.txt", "b.txt", "c.txt", "sub"], "sorted by name");
    let cut = names(conn, 2);
    assert_eq!(cut.len(), 2, "at most `max`");
    assert!(cut.windows(2).all(|w| w[0] <= w[1]), "what is kept is sorted: {cut:?}");
    assert!(conn.list(&p("missing"), 10).is_err(), "a folder that isn't there");
    assert!(conn.rename(&p("a.txt"), &p("b.txt"), false).is_err(), "a rename onto a file fails without `replace`");
    conn.rename(&p("a.txt"), &p("b.txt"), true).unwrap();
    assert_eq!(conn.stat(&p("a.txt")).unwrap(), None);
    let mut got = Vec::new();
    assert_eq!(conn.download(&p("b.txt"), &mut got, &mut |_| true), Ok(1), "a download answers the bytes it got");
    assert_eq!(got, b"a");
    assert!(conn.upload(&mut std::io::Cursor::new(b"zz".to_vec()), &p("z.txt"), false, &mut |_| false).is_err(), "a tick that says stop stops it");
    assert_eq!(conn.stat(&p("z.txt")).unwrap(), None, "and leaves nothing");
    conn.remove(&p("b.txt"), false).unwrap();
    conn.remove(&p("sub"), true).unwrap();
    assert!(conn.remove(&p("sub"), true).is_err(), "removing what isn't there fails");
}

#[test]
fn the_fake_connection_keeps_the_contract_of_the_trait() {
    let mut conn = Conn(Arc::default());
    conn.0.lock().unwrap().dirs.insert("/work".into());
    conn_contract(&mut conn, "/work");
}
