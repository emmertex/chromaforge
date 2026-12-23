//! The `sftp.*` host calls (host feature `sftp`): files on an SFTP server the plug-in may reach
//! (permission `sftp: [hosts]`).
//!
//! | method          | params                                   | answer                          |
//! |-----------------|------------------------------------------|---------------------------------|
//! | `sftp.hostKey`  | `{server}`                               | `{host, port, fingerprint, trusted}` (no login) |
//! | `sftp.stat`     | `{server, path}`                         | `{size, mtime, dir}` or null    |
//! | `sftp.list`     | `{server, path}`                         | `[{name, dir, size, mtime}]`    |
//! | `sftp.mkdir`    | `{server, path, parents?}`               | null                            |
//! | `sftp.rename`   | `{server, from, to, overwrite?}` (a file at `to` replaced only with `overwrite`) | null |
//! | `sftp.remove`   | `{server, path}` (a file, or an empty folder) | null                       |
//! | `sftp.upload`   | `{server, from: a readable file, to, overwrite?}` | `{size}`               |
//! | `sftp.download` | `{server, from, to: a writable path, overwrite?}` | `{size}`               |
//!
//! `server` is the name of an upload server the user saved (`web.saveServer`: its login, folder
//! and pinned host key are the app's; the plug-in never sees the password), or `{host, port?,
//! user, path?, passwordSecret? | keyFile?, passphraseSecret?}`: the login is one of the
//! plug-in's own secrets (`secrets`) or a private key file it may read. Remote paths are the
//! server's; a relative one is taken from the server's `path` (or the folder the login starts
//! in).
//!
//! A saved server is used only when its host is one of the plug-in's `sftp` hosts and the user
//! lent it to the plug-in by name ([`Group::SavedServer`], asked about when a command they started
//! names it); its login is read from the app's secret store only when a call logs in. With a
//! folder saved for it, the plug-in's paths stay inside that folder (no `..`, an absolute path
//! only below it); without one it reaches whatever the account reaches.
//!
//! A host key must be trusted before anything is sent. A saved server's is the one pinned for it
//! in the app (Trust Upload Server Host Key, `web.trustServer`), and nothing else: any other key
//! fails naming it, and only the app's own command can trust it. For a login the plug-in gives,
//! it is one the user trusted for this plug-in ([`Group::HostKey`]); any other key (unknown, or
//! changed) fails with its fingerprint, and the user is asked about it as about any permission
//! when a command they started meets it.
//!
//! The connection ([`HostApi::sftp_open`]) is kept for the rest of the plug-in call: the next
//! `sftp.*` call naming the same server and login reuses it (at most [`MAX_SFTP_SESSIONS`] at
//! once); it closes when the call ends. Transfers stream through the host: in a job their time
//! doesn't count against the call's wall-clock budget, their bytes show on the row and a cancel
//! stops them; elsewhere they stop when the budget runs out.

use std::io::{Read, Write};
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::context::{COPY_TICK, CallContext, JobUnit, MAX_LIST, SecretOp, SecretRequest};
use crate::permissions::{Group, Permissions, Request, host_key_key, saved_server_value};

/// Most SFTP connections one plug-in call keeps open; opening another closes the oldest.
pub const MAX_SFTP_SESSIONS: usize = 4;
/// Longest remote path the calls take, in bytes.
pub const MAX_REMOTE_PATH: usize = 4096;
/// Largest private key file `keyFile` names, in bytes.
pub const MAX_KEY_FILE: u64 = 64 * 1024;
/// Longest user name, in characters.
pub const MAX_SFTP_USER: usize = 256;
/// Most folders `sftp.mkdir {parents: true}` makes.
pub const MAX_MKDIR_DEPTH: usize = 64;

/// The `sftp.*` host methods, from one table: what [`Method::parse`] knows, what
/// [`CallContext::dispatch`](crate::context::CallContext::dispatch) hands to [`CallContext::sftp_call`]
/// and what a read-only call (a prepare step) refuses (`writes`) all come from it, so a method
/// added here is dispatched and, when it writes, refused where it must be.
macro_rules! methods {
    ($($variant:ident => $name:literal, writes: $writes:literal;)*) => {
        /// An `sftp.*` host method.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Method {
            $($variant),*
        }

        impl Method {
            /// Every method, in the order of the table.
            pub const ALL: &'static [Method] = &[$(Method::$variant),*];

            /// The method's name as a plug-in calls it (`sftp.stat`).
            pub fn name(self) -> &'static str {
                match self {
                    $(Method::$variant => $name),*
                }
            }

            /// Whether it changes something (refused in a read-only call).
            pub fn writes(self) -> bool {
                match self {
                    $(Method::$variant => $writes),*
                }
            }
        }
    };
}

methods! {
    HostKey => "sftp.hostKey", writes: false;
    Stat => "sftp.stat", writes: false;
    List => "sftp.list", writes: false;
    Mkdir => "sftp.mkdir", writes: true;
    Rename => "sftp.rename", writes: true;
    Remove => "sftp.remove", writes: true;
    Upload => "sftp.upload", writes: true;
    Download => "sftp.download", writes: true;
}

impl Method {
    /// The method called `name`, if it is one of ours.
    pub fn parse(name: &str) -> Option<Method> {
        Method::ALL.iter().copied().find(|m| m.name() == name)
    }
}

/// How a connection logs in. Its `Debug` never shows the secret.
#[derive(Clone, PartialEq, Eq)]
pub enum SftpLogin {
    Password(String),
    /// A private key's text (OpenSSH / PEM) and its passphrase.
    Key {
        pem: String,
        passphrase: Option<String>,
    },
}

impl std::fmt::Debug for SftpLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SftpLogin::Password(_) => f.write_str("Password(..)"),
            SftpLogin::Key { passphrase, .. } => write!(f, "Key {{ passphrase: {} }}", if passphrase.is_some() { "(..)" } else { "none" }),
        }
    }
}

/// What [`HostApi::sftp_open`](crate::HostApi::sftp_open) connects to, checked: a host the
/// plug-in may reach, a port, a user and a login. `pins`: the host key fingerprints (`SHA256:…`)
/// trusted for it; the host logs in only when the server's key is one of them, and sends nothing
/// otherwise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SftpTarget {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub login: SftpLogin,
    pub pins: Vec<String>,
}

/// An upload server the user saved (`web.saveServer`), as
/// [`HostApi::sftp_server`](crate::HostApi::sftp_server) gives it: where it is, its folder, the
/// host key pinned for it (empty: none) and, when asked for, its login (the saved password or
/// key).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedServer {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub path: String,
    pub pin: String,
    pub login: Option<SftpLogin>,
}

/// Why [`HostApi::sftp_open`](crate::HostApi::sftp_open) gave no connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SftpOpenError {
    /// The server's host key is `fingerprint`, none of the target's `pins`; nothing was sent.
    HostKey { fingerprint: String },
    /// Anything else (unreachable, the login rejected, no SFTP, not part of this build).
    Failed(String),
}

/// A remote file or folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SftpStat {
    pub dir: bool,
    /// Its size in bytes (0 for a folder).
    pub size: u64,
    /// When it last changed, in seconds since 1970.
    pub mtime: Option<i64>,
}

/// One entry of a remote folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SftpEntry {
    pub name: String,
    pub stat: SftpStat,
}

/// A logged-in SFTP connection, held for one plug-in call. Paths are the server's.
pub trait SftpConn {
    /// Whether the server hung up: the next call connects again.
    fn is_closed(&self) -> bool;
    /// The file or folder at `path`; none when nothing is there.
    fn stat(&mut self, path: &str) -> Result<Option<SftpStat>, String>;
    /// Folder `path`'s entries, sorted by name, at most `max`.
    fn list(&mut self, path: &str, max: usize) -> Result<Vec<SftpEntry>, String>;
    /// Makes folder `path` (its parent exists).
    fn mkdir(&mut self, path: &str) -> Result<(), String>;
    /// Renames `from` to `to`; with `replace`, a file at `to` is replaced (never lost on the way).
    fn rename(&mut self, from: &str, to: &str, replace: bool) -> Result<(), String>;
    /// Deletes file `path`, or with `dir` empty folder `path`.
    fn remove(&mut self, path: &str, dir: bool) -> Result<(), String>;
    /// Streams `from` into file `to` (through a temporary name; something at `to` is replaced only
    /// with `overwrite`). `tick(bytes sent)` returning false stops it ("cancelled"). → the bytes
    /// sent.
    fn upload(&mut self, from: &mut dyn Read, to: &str, overwrite: bool, tick: &mut dyn FnMut(u64) -> bool) -> Result<u64, String>;
    /// Streams file `from` into `to`. `tick(bytes received)` returning false stops it. → the
    /// bytes received.
    fn download(&mut self, from: &str, to: &mut dyn Write, tick: &mut dyn FnMut(u64) -> bool) -> Result<u64, String>;
}

/// How a call's `server` logs in, before its secrets are read.
enum LoginSpec {
    /// A saved server's own, by its name (read when a call logs in).
    Saved(String),
    Password {
        secret: String,
    },
    Key {
        file: PathBuf,
        passphrase: Option<String>,
    },
    /// None given (enough for `sftp.hostKey`).
    None,
}

/// A call's `server`, checked.
struct Spec {
    /// Which connection it is: the server and its login (never a secret's value).
    key: String,
    host: String,
    port: u16,
    user: String,
    /// What relative remote paths start from.
    base: String,
    /// The pinned key of a saved server.
    saved_pin: Option<String>,
    /// Paths stay inside `base` (a saved server's folder).
    confined: bool,
    login: LoginSpec,
}

/// A `Write` into a chunked local write.
struct ToFile<'a>(&'a mut crate::safe_io::ChunkedWrite);

impl Write for ToFile<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn stat_json(s: &SftpStat) -> Value {
    json!({"size": s.size, "mtime": s.mtime, "dir": s.dir})
}

fn secret_name(p: &Value, method: &str, key: &str) -> Result<Option<String>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(n)) if crate::manifest::valid_id(n) => Ok(Some(n.clone())),
        Some(_) => Err(format!("{method}: `{key}` must name one of the plug-in's secrets (1-64 characters of A-Z a-z 0-9 . _ -)")),
    }
}

/// A host name as a call gives it: lower-case letters, digits, `-` and `.`.
fn host_name(h: &str) -> Option<String> {
    let h = h.trim().to_ascii_lowercase();
    let ok = !h.is_empty()
        && h.len() <= 253
        && h.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        && !h.starts_with('.')
        && !h.ends_with('.');
    ok.then_some(h)
}

/// A remote path: 1-[`MAX_REMOTE_PATH`] bytes, no NUL or line breaks.
fn remote_text<'v>(p: &'v Value, method: &str, key: &str) -> Result<&'v str, String> {
    match p.get(key) {
        Some(Value::String(s)) if !s.is_empty() && s.len() <= MAX_REMOTE_PATH && !s.contains(['\0', '\n', '\r']) => Ok(s),
        _ => Err(format!("{method}: `{key}` must be a remote path (1-{MAX_REMOTE_PATH} bytes, no NUL or line breaks)")),
    }
}

impl CallContext<'_> {
    /// An `sftp.*` call: everything it names checked (and a file to send opened) before the
    /// connection is made.
    pub(crate) fn sftp_call(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        use crate::context::{bool_arg, str_arg};
        if !p.is_object() {
            return Err(format!("{method}: params must be an object with `server`"));
        }
        let Some(kind) = Method::parse(method) else {
            return Err(format!("unknown host method {method:?}"));
        };
        let spec = self.sftp_spec(method, kind, p)?;
        let op = match kind {
            Method::HostKey => {
                let pins = self.sftp_pins(&spec);
                let started = std::time::Instant::now();
                let r = self.host.sftp_host_key(&spec.host, spec.port);
                self.sftp_pause(started);
                let fp = r.map_err(|e| format!("{method} {}: {e}", spec.host))?;
                return Ok(json!({"host": spec.host, "port": spec.port, "fingerprint": fp, "trusted": pins.contains(&fp)}));
            }
            Method::Stat => Op::Stat(Self::remote(&spec, p, method, "path")?),
            Method::List => Op::List(Self::remote(&spec, p, method, "path")?),
            Method::Mkdir => {
                let path = Self::remote(&spec, p, method, "path")?;
                if !bool_arg(p, method, "parents")? {
                    Op::Mkdir(vec![path])
                } else {
                    // each folder from the top, made when missing
                    let absolute = path.starts_with('/');
                    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
                    if parts.len() > MAX_MKDIR_DEPTH {
                        return Err(format!("{method}: at most {MAX_MKDIR_DEPTH} folders deep"));
                    }
                    if parts.contains(&"..") {
                        return Err(format!("{method}: {path}: `..` with `parents`"));
                    }
                    let mut at = String::new();
                    let mut all = Vec::new();
                    for part in parts {
                        at = if at.is_empty() && !absolute { part.to_string() } else { format!("{at}/{part}") };
                        all.push(at.clone());
                    }
                    Op::MkdirAll(all)
                }
            }
            Method::Rename => {
                Op::Rename(Self::remote(&spec, p, method, "from")?, Self::remote(&spec, p, method, "to")?, bool_arg(p, method, "overwrite")?)
            }
            Method::Remove => Op::Remove(Self::remote(&spec, p, method, "path")?),
            Method::Upload => {
                let from = self.path(str_arg(p, "from")?, false, true)?;
                let to = Self::remote(&spec, p, method, "to")?;
                let overwrite = bool_arg(p, method, "overwrite")?;
                let (file, size) = crate::safe_io::open_checked(&from).map_err(|e| format!("{method}: {}: {e}", from.display()))?;
                Op::Upload { file, size, to, overwrite }
            }
            Method::Download => {
                let from = Self::remote(&spec, p, method, "from")?;
                let to = self.path(str_arg(p, "to")?, true, true)?;
                let overwrite = bool_arg(p, method, "overwrite")?;
                crate::safe_io::exists_check(&to, overwrite).map_err(|e| format!("{method}: {}: {e}", to.display()))?;
                if !to.parent().is_some_and(std::path::Path::is_dir) {
                    return Err(format!("{method}: {}: its folder doesn't exist (make it with fs.mkdir)", to.display()));
                }
                Op::Download { from, to, overwrite }
            }
        };
        let i = self.sftp_session(method, spec.key.clone(), &spec)?;
        match op {
            Op::Stat(path) => Ok(self.sftp_conn(i)?.stat(&path)?.as_ref().map_or(Value::Null, stat_json)),
            Op::List(path) => {
                let entries = self.sftp_conn(i)?.list(&path, MAX_LIST)?;
                Ok(Value::Array(
                    entries.iter().map(|e| json!({"name": e.name, "dir": e.stat.dir, "size": e.stat.size, "mtime": e.stat.mtime})).collect(),
                ))
            }
            Op::Mkdir(paths) => {
                let conn = self.sftp_conn(i)?;
                for path in paths {
                    conn.mkdir(&path)?;
                }
                Ok(Value::Null)
            }
            Op::MkdirAll(paths) => {
                let conn = self.sftp_conn(i)?;
                for at in paths {
                    match conn.stat(&at)? {
                        Some(s) if s.dir => {}
                        Some(_) => return Err(format!("{method}: {at}: a file is there")),
                        None => conn.mkdir(&at)?,
                    }
                }
                Ok(Value::Null)
            }
            Op::Rename(from, to, overwrite) => {
                let conn = self.sftp_conn(i)?;
                // as every other transfer call: nothing at `to` is replaced unless asked
                let there = conn.stat(&to)?;
                match there {
                    Some(s) if s.dir => return Err(format!("{method}: {to}: a folder is there")),
                    Some(_) if !overwrite => {
                        return Err(format!("{method}: {to}: something is there already (give `overwrite: true` to replace it)"));
                    }
                    _ => {}
                }
                conn.rename(&from, &to, there.is_some())?;
                Ok(Value::Null)
            }
            Op::Remove(path) => {
                let conn = self.sftp_conn(i)?;
                let st = conn.stat(&path)?.ok_or_else(|| format!("{method}: {path}: nothing is there"))?;
                conn.remove(&path, st.dir)?;
                Ok(Value::Null)
            }
            Op::Upload { mut file, size, to, overwrite } => {
                let n = self.sftp_transfer(method, size, |ctx, tick| {
                    ctx.sftp_conn(i)?.upload(&mut file, &to, overwrite, tick).map_err(|e| format!("{method} {to}: {e}"))
                })?;
                Ok(json!({"size": n}))
            }
            Op::Download { from, to, overwrite } => self.sftp_download(i, &from, &to, overwrite),
        }
    }

    fn sftp_conn(&mut self, i: usize) -> Result<&mut Box<dyn SftpConn>, String> {
        self.sftp.get_mut(i).map(|(_, c)| c).ok_or_else(|| "the SFTP connection is gone".to_string())
    }

    /// Time spent on the network in a job doesn't count against the call's budget.
    fn sftp_pause(&mut self, started: std::time::Instant) {
        if self.job.is_some() {
            self.paused = self.paused.saturating_add(started.elapsed());
        }
    }

    /// The remote path in `p[key]`, a relative one taken from the server's folder; for a saved
    /// server with a folder, one inside it.
    fn remote(spec: &Spec, p: &Value, method: &str, key: &str) -> Result<String, String> {
        let path = remote_text(p, method, key)?;
        let base = spec.base.trim_end_matches('/');
        if spec.confined {
            let outside = || format!("{method}: {path}: outside the saved server's folder {}", spec.base);
            if path.split('/').any(|part| part == "..") {
                return Err(outside());
            }
            if path.starts_with('/') {
                let root = if base.is_empty() { "/" } else { base };
                let inside =
                    spec.base.starts_with('/') && (root == "/" || path == root || path.strip_prefix(root).is_some_and(|r| r.starts_with('/')));
                if !inside {
                    return Err(outside());
                }
            }
        }
        Ok(if path.starts_with('/') || spec.base.is_empty() {
            path.to_string()
        } else if base.is_empty() {
            format!("/{path}")
        } else {
            format!("{base}/{path}")
        })
    }

    /// `p.server`, checked: a host the plug-in may reach over SFTP and how to log in.
    fn sftp_spec(&mut self, method: &str, kind: Method, p: &Value) -> Result<Spec, String> {
        let spec = match p.get("server") {
            Some(Value::String(name)) => {
                let name = name.trim();
                if name.is_empty() || name.chars().count() > 128 {
                    return Err(format!("{method}: `server` must name a saved upload server (1-128 characters)"));
                }
                if self.perms.sftp.is_empty() && self.askable.sftp.is_empty() {
                    return Err(format!("{method}: this plug-in asks for no `sftp` hosts"));
                }
                let lent = saved_server_value(name).ok_or_else(|| format!("{method}: `server` must name a saved upload server"))?;
                // where it is, without its login (nothing is read from the keychain yet)
                let saved = self.host.sftp_server(name, false).map_err(|e| format!("{method}: {e}"))?;
                let host = host_name(&saved.host).ok_or_else(|| format!("{method}: the saved server {name:?} has no usable host"))?;
                if !self.perms.allows_sftp(&host) {
                    // its host isn't told: the plug-in may not reach it
                    let asked = self.askable.sftp.iter().find(|h| Permissions { sftp: vec![(*h).clone()], ..Default::default() }.allows_sftp(&host));
                    return Err(match asked.cloned() {
                        Some(h) => format!("{method}: the saved server {name:?}: {}", self.refuse(Request::value(Group::Sftp, h))),
                        None => format!("{method}: the saved server {name:?} is not on one of the `sftp` hosts this plug-in asks for"),
                    });
                }
                // its login is the user's: lent by name
                let r = Request::value(Group::SavedServer, lent.clone());
                if !self.perms.holds(&r) {
                    return Err(format!("{method}: the saved server {name:?}: {}", self.refuse(r)));
                }
                let base = saved.path.trim().to_string();
                Spec {
                    key: format!("saved:{lent}"),
                    host,
                    port: if saved.port == 0 { 22 } else { saved.port },
                    user: saved.user.clone(),
                    confined: !base.is_empty(),
                    base,
                    saved_pin: Some(saved.pin.trim().to_string()).filter(|p| !p.is_empty()),
                    login: LoginSpec::Saved(name.to_string()),
                }
            }
            Some(o @ Value::Object(_)) => {
                const E: &str = "`server` must be a saved server's name or {host, port?, user, path?, passwordSecret? | keyFile?, passphraseSecret?}";
                let host = o.get("host").and_then(Value::as_str).and_then(host_name).ok_or_else(|| format!("{method}: {E}: bad `host`"))?;
                let port = match o.get("port") {
                    None | Some(Value::Null) => 22,
                    Some(v) => v
                        .as_u64()
                        .and_then(|p| u16::try_from(p).ok())
                        .filter(|p| *p != 0)
                        .ok_or_else(|| format!("{method}: `port` must be 1-65535"))?,
                };
                let user = match o.get("user") {
                    None | Some(Value::Null) if kind == Method::HostKey => String::new(),
                    Some(Value::String(u)) if !u.trim().is_empty() && u.chars().count() <= MAX_SFTP_USER && !u.chars().any(char::is_control) => {
                        u.trim().to_string()
                    }
                    _ => return Err(format!("{method}: `user` must be a user name (1-{MAX_SFTP_USER} characters)")),
                };
                let base = match o.get("path") {
                    None | Some(Value::Null) => String::new(),
                    Some(_) => remote_text(o, method, "path")?.to_string(),
                };
                let password = secret_name(o, method, "passwordSecret")?;
                let passphrase = secret_name(o, method, "passphraseSecret")?;
                let key_file = match o.get("keyFile") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(f)) => Some(f.clone()),
                    Some(_) => return Err(format!("{method}: `keyFile` must be a path")),
                };
                let login = match (password, key_file) {
                    (Some(_), Some(_)) => return Err(format!("{method}: give `passwordSecret` or `keyFile`, not both")),
                    (Some(secret), None) if passphrase.is_none() => LoginSpec::Password { secret },
                    (Some(_), None) => return Err(format!("{method}: `passphraseSecret` goes with `keyFile`")),
                    (None, Some(f)) => LoginSpec::Key { file: self.path(&f, false, true)?, passphrase },
                    (None, None) if kind == Method::HostKey => LoginSpec::None,
                    (None, None) => return Err(format!("{method}: `server` needs `passwordSecret` or `keyFile` to log in")),
                };
                let how = match &login {
                    LoginSpec::Password { secret } => format!("password:{secret}"),
                    LoginSpec::Key { file, passphrase } => format!("key:{}:{}", file.display(), passphrase.as_deref().unwrap_or("")),
                    _ => String::new(),
                };
                Spec { key: format!("{user}@{host}:{port}|{base}|{how}"), host, port, user, base, saved_pin: None, confined: false, login }
            }
            _ => return Err(format!("{method}: missing `server` (a saved upload server's name, or {{host, port?, user, …}})")),
        };
        if !matches!(spec.login, LoginSpec::Saved(_)) && !self.perms.allows_sftp(&spec.host) {
            let asked = self.askable.sftp.iter().find(|h| Permissions { sftp: vec![(*h).clone()], ..Default::default() }.allows_sftp(&spec.host));
            return Err(match asked.cloned() {
                Some(h) => format!("{}: {}", spec.host, self.refuse(Request::value(Group::Sftp, h))),
                None => format!("{}: not one of the `sftp` hosts this plug-in asks for", spec.host),
            });
        }
        Ok(spec)
    }

    /// The host key fingerprints trusted for the server: a saved server's own pin only (the user's
    /// login never goes to a key the app didn't pin), or those the user trusted for this plug-in.
    fn sftp_pins(&self, spec: &Spec) -> Vec<String> {
        match spec.login {
            LoginSpec::Saved(_) => spec.saved_pin.iter().cloned().collect(),
            _ => self.perms.host_keys_for(&spec.host, spec.port),
        }
    }

    /// The plug-in's secret `name`, which must be kept.
    fn sftp_secret(&mut self, method: &str, name: &str) -> Result<String, String> {
        if !self.perms.secrets {
            return Err(format!("{method}: {}", self.refuse(Request::group(Group::Secrets))));
        }
        let req = SecretRequest { plugin: self.plugin.to_string(), name: name.to_string(), op: SecretOp::Get };
        let v = self.host.secret(&req).map_err(|e| format!("{method}: secret {name}: {e}"))?;
        let v = v.as_str().map(str::to_string).ok_or_else(|| format!("{method}: no secret named {name:?} is kept (set it with secrets.set)"))?;
        crate::context::remember_secret(self.seen_secrets, &v);
        Ok(v)
    }

    /// The connection for `spec`: the one this call opened already, or a new one (index in
    /// [`CallContext::sftp`]).
    fn sftp_session(&mut self, method: &str, key: String, spec: &Spec) -> Result<usize, String> {
        if let Some(i) = self.sftp.iter().position(|(k, _)| *k == key) {
            if self.sftp.get(i).is_some_and(|(_, c)| !c.is_closed()) {
                return Ok(i);
            }
            self.sftp.remove(i);
        }
        let login = match &spec.login {
            LoginSpec::Saved(name) => {
                let saved = self.host.sftp_server(name, true).map_err(|e| format!("{method}: {e}"))?;
                // changed since this call looked: its new host is checked again on the next call
                if host_name(&saved.host).as_deref() != Some(spec.host.as_str()) || (if saved.port == 0 { 22 } else { saved.port }) != spec.port {
                    return Err(format!("{method}: the saved server {name:?} changed while the call ran; try again"));
                }
                saved.login.ok_or_else(|| format!("{method}: the saved server {name:?} has no login"))?
            }
            LoginSpec::Password { secret } => SftpLogin::Password(self.sftp_secret(method, secret)?),
            LoginSpec::Key { file, passphrase } => {
                let bytes = crate::safe_io::read_checked(file, MAX_KEY_FILE).map_err(|e| format!("{method}: {}: {e}", file.display()))?;
                let pem = String::from_utf8(bytes).map_err(|_| format!("{method}: {}: not a private key file", file.display()))?;
                let passphrase = match passphrase {
                    Some(name) => Some(self.sftp_secret(method, name)?),
                    None => None,
                };
                SftpLogin::Key { pem, passphrase }
            }
            LoginSpec::None => return Err(format!("{method}: `server` needs `passwordSecret` or `keyFile` to log in")),
        };
        let pins = self.sftp_pins(spec);
        let target = SftpTarget { host: spec.host.clone(), port: spec.port, user: spec.user.clone(), login, pins: pins.clone() };
        let started = std::time::Instant::now();
        let r = self.host.sftp_open(&target);
        self.sftp_pause(started);
        match r {
            Ok(conn) => {
                if self.sftp.len() >= MAX_SFTP_SESSIONS {
                    self.sftp.remove(0);
                }
                self.sftp.push((key, conn));
                Ok(self.sftp.len().saturating_sub(1))
            }
            Err(SftpOpenError::HostKey { fingerprint }) => Err(self.sftp_untrusted(method, spec, &fingerprint, &pins)),
            Err(SftpOpenError::Failed(e)) => Err(format!("{method} {}: {e}", spec.host)),
        }
    }

    /// The error for a server whose host key (`fp`) isn't trusted: with the user there to ask,
    /// noted for the prompt; else it names the key and how the user gets asked.
    fn sftp_untrusted(&mut self, method: &str, spec: &Spec, fp: &str, pins: &[String]) -> String {
        if let LoginSpec::Saved(name) = &spec.login {
            // the app's pin, which only the app's own command changes
            let why = if pins.is_empty() { "has no host key trusted yet" } else { "has a host key other than the one trusted for it" };
            return format!(
                "{method}: the saved upload server {name:?} {why} (the server's is {fp}); nothing was sent. If it is right, the user trusts it in the app (Trust Upload Server Host Key)"
            );
        }
        let at = format!("{}:{}", spec.host, spec.port);
        let shown = if pins.is_empty() {
            format!("{method}: the host key of {at} is not trusted yet; its fingerprint is {fp}")
        } else {
            format!("{method}: the host key of {at} changed: it is {fp}, not {}; nothing was sent", pins.join(" or "))
        };
        match host_key_key(&spec.host, spec.port, fp) {
            Some(key) if self.asking || self.denied.contains(&Request::value(Group::HostKey, key.clone())) => {
                format!("{shown}: {}", self.refuse(Request::value(Group::HostKey, key)))
            }
            Some(_) => format!("{shown}; the user is asked to trust it when a command they start from the plug-in's menu meets it"),
            None => format!("{shown} (not a fingerprint the app can keep)"),
        }
    }

    /// A transfer's tick: its bytes to the job's row (every [`COPY_TICK`]); false once the job is
    /// cancelled or, outside a job, the call's budget has run out (`late`).
    fn sftp_transfer<T>(
        &mut self,
        method: &str,
        total: u64,
        run: impl FnOnce(&mut Self, &mut dyn FnMut(u64) -> bool) -> Result<T, String>,
    ) -> Result<T, String> {
        let (job, deadline, halt) = (self.job, self.deadline, self.stop);
        let mut late = false;
        let mut shown: Option<std::time::Instant> = None;
        let mut tick = |done: u64| match job {
            Some(j) => {
                if shown.is_none_or(|t| t.elapsed() >= COPY_TICK) {
                    j.progress(done, total, JobUnit::Bytes);
                    shown = Some(std::time::Instant::now());
                }
                !j.cancelled()
            }
            None if halt.is_some_and(|s| s.cancelled()) => false,
            None => {
                late = deadline.is_some_and(|d| std::time::Instant::now() >= d);
                !late
            }
        };
        let started = std::time::Instant::now();
        let r = run(self, &mut tick);
        self.sftp_pause(started);
        if let Some(halt) = halt.filter(|s| r.is_err() && s.cancelled()) {
            return Err(format!("{method}: {}", crate::context::stopped(halt)));
        }
        if late && r.is_err() {
            return Err(format!(
                "{method}: the call's time budget ran out (a command declared as a job (\"job\": true) may transfer for as long as it takes)"
            ));
        }
        r
    }

    /// `sftp.download`, checked: remote `from` streamed into `to` → `{size}`; nothing is left at
    /// `to` unless it all came.
    fn sftp_download(&mut self, i: usize, from: &str, to: &std::path::Path, overwrite: bool) -> Result<Value, String> {
        const M: &str = "sftp.download";
        let st = self.sftp_conn(i)?.stat(from)?.ok_or_else(|| format!("{M}: {from}: nothing is there"))?;
        if st.dir {
            return Err(format!("{M}: {from}: a folder, not a file"));
        }
        let mut w = crate::safe_io::ChunkedWrite::begin(to, overwrite).map_err(|e| format!("{M}: {}: {e}", to.display()))?;
        self.sftp_transfer(M, st.size, |ctx, tick| {
            ctx.sftp_conn(i)?.download(from, &mut ToFile(&mut w), tick).map_err(|e| format!("{M} {from}: {e}"))
        })?;
        let n = w.finish().map_err(|e| format!("{M}: {}: {e}", to.display()))?;
        Ok(json!({"size": n}))
    }
}

/// What an `sftp.*` call does once connected, checked beforehand.
enum Op {
    Stat(String),
    List(String),
    Mkdir(Vec<String>),
    /// Each folder from the top, made when missing.
    MkdirAll(Vec<String>),
    /// From, to, overwrite.
    Rename(String, String, bool),
    Remove(String),
    Upload {
        file: std::fs::File,
        size: u64,
        to: String,
        overwrite: bool,
    },
    Download {
        from: String,
        to: PathBuf,
        overwrite: bool,
    },
}
