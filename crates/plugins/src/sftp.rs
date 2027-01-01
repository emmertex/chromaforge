//! The `sftp.*` host calls (host feature `sftp`): files on an SFTP server the plug-in may reach
//! (permission `sftp: [hosts]`).
//!
//! | method          | params                                   | answer                          |
//! |-----------------|------------------------------------------|---------------------------------|
//! | `sftp.hostKey`  | `{server}`                               | `{host, port, fingerprint, trusted}` (no login) |
//! | `sftp.stat`     | `{server, path}`                         | `{size, mtime, dir}` or null    |
//! | `sftp.list`     | `{server, path}`                         | `[{name, dir, size, mtime}]` (at most [`MAX_LIST`]: a longer folder is cut after the first ones the server sends, then sorted) |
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
//! folder saved for it, the plug-in's paths stay inside that folder (no `..`, nor one behind a
//! `\`, an absolute path only below it; the folder itself is never removed nor renamed); without
//! one it reaches whatever the account reaches. The check is on the path's text: a link made
//! on the server that leads out of the folder is the server's.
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
//! stops them; elsewhere they stop when the budget runs out. A download that brings a different
//! number of bytes than the server said the file has fails, and an upload whose file changed on
//! the way fails naming it.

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
    /// Folder `path`'s entries, sorted by name, at most `max`: a folder with more is cut short
    /// after the first `max` the server sends (in its order, not by name), and what was kept is
    /// sorted.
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

/// A `Write` into a chunked local write that takes at most `left` more bytes (what the server
/// said the file has): a stream that goes on past it is refused.
struct ToFile<'a> {
    to: &'a mut crate::safe_io::ChunkedWrite,
    left: u64,
}

impl Write for ToFile<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = buf.len() as u64;
        if n > self.left {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "more bytes came than the server said the file has"));
        }
        self.to.write(buf)?;
        self.left = self.left.saturating_sub(n);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Longest server-written text (an error message) kept in an answer, in characters.
const MAX_SERVER_TEXT: usize = 500;

/// Text a server wrote, for an answer: control characters (a line break) become spaces, and it
/// stops after [`MAX_SERVER_TEXT`] characters.
fn server_text(e: &str) -> String {
    let mut out: String = e.chars().map(|c| if c.is_control() { ' ' } else { c }).take(MAX_SERVER_TEXT).collect();
    if e.chars().nth(MAX_SERVER_TEXT).is_some() {
        out.push('…');
    }
    out
}

/// A connection's answer with its error text made safe to hand on ([`server_text`]).
fn from_server<T>(r: Result<T, String>) -> Result<T, String> {
    r.map_err(|e| server_text(&e))
}

/// Whether a name a server listed is a file name: not empty, not `.` or `..`, no `/` or NUL.
fn file_name_ok(n: &str) -> bool {
    !n.is_empty() && n != "." && n != ".." && !n.contains(['/', '\0'])
}

/// `path` as the server's folder test sees it: empty and `.` parts dropped, one `/` between the
/// rest, a leading `/` kept.
fn normal(path: &str) -> String {
    let joined = path.split('/').filter(|s| !s.is_empty() && *s != ".").collect::<Vec<_>>().join("/");
    if path.starts_with('/') { format!("/{joined}") } else { joined }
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

/// A host name as a call gives it, lower-cased: one a manifest's `sftp` hosts can name without a
/// wildcard ([`crate::permissions::single_host`]).
fn host_name(h: &str) -> Option<String> {
    let h = h.trim().to_ascii_lowercase();
    crate::permissions::single_host(&h).then_some(h)
}

/// A saved server's record as a call uses it, its login aside: the one reading of it, for the
/// connection's key and for the check that it didn't change before its login is used.
struct SavedRecord {
    host: String,
    port: u16,
    user: String,
    base: String,
    pin: Option<String>,
}

impl SavedRecord {
    /// `None`: its host is not a host name.
    fn of(saved: &SavedServer) -> Option<Self> {
        Some(Self {
            host: host_name(&saved.host)?,
            port: if saved.port == 0 { 22 } else { saved.port },
            user: saved.user.clone(),
            base: saved.path.trim().to_string(),
            pin: Some(saved.pin.trim().to_string()).filter(|p| !p.is_empty()),
        })
    }

    /// The connection's key for the server saved as `lent`: a record saved again since (any of
    /// these fields) is another one.
    fn key(&self, lent: &str) -> String {
        json!(["saved", lent, self.user, self.host, self.port, self.base, self.pin]).to_string()
    }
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
                let fp = r.map_err(|e| format!("{method} {}: {}", spec.host, server_text(&e)))?;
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
                    if spec.confined {
                        // never a folder above the saved one: those are the account's, not the plug-in's
                        let root = normal(&spec.base);
                        all.retain(|a| root.is_empty() || root == "/" || *a == root || a.starts_with(&format!("{root}/")));
                    }
                    Op::MkdirAll(all)
                }
            }
            Method::Rename => {
                let from = Self::remote(&spec, p, method, "from")?;
                Self::not_the_saved_folder(&spec, method, &from)?;
                Op::Rename(from, Self::remote(&spec, p, method, "to")?, bool_arg(p, method, "overwrite")?)
            }
            Method::Remove => {
                let path = Self::remote(&spec, p, method, "path")?;
                Self::not_the_saved_folder(&spec, method, &path)?;
                Op::Remove(path)
            }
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
            Op::Stat(path) => Ok(from_server(self.sftp_conn(i)?.stat(&path))?.as_ref().map_or(Value::Null, stat_json)),
            Op::List(path) => {
                let entries = from_server(self.sftp_conn(i)?.list(&path, MAX_LIST))?;
                // what a server calls an entry is a plain name: never a path (a plug-in may join it into one)
                if let Some(e) = entries.iter().find(|e| !file_name_ok(&e.name)) {
                    return Err(format!("{method}: {path}: the server listed {:?}, which is not a file name", server_text(&e.name)));
                }
                Ok(Value::Array(
                    entries.iter().map(|e| json!({"name": e.name, "dir": e.stat.dir, "size": e.stat.size, "mtime": e.stat.mtime})).collect(),
                ))
            }
            Op::Mkdir(paths) => {
                let conn = self.sftp_conn(i)?;
                for path in paths {
                    from_server(conn.mkdir(&path))?;
                }
                Ok(Value::Null)
            }
            Op::MkdirAll(paths) => {
                let conn = self.sftp_conn(i)?;
                for at in paths {
                    match from_server(conn.stat(&at))? {
                        Some(s) if s.dir => {}
                        Some(_) => return Err(format!("{method}: {at}: a file is there")),
                        None => from_server(conn.mkdir(&at))?,
                    }
                }
                Ok(Value::Null)
            }
            Op::Rename(from, to, overwrite) => {
                let conn = self.sftp_conn(i)?;
                // as every other transfer call: nothing at `to` is replaced unless asked
                let there = from_server(conn.stat(&to))?;
                match there {
                    Some(s) if s.dir => return Err(format!("{method}: {to}: a folder is there")),
                    Some(_) if !overwrite => {
                        return Err(format!("{method}: {to}: something is there already (give `overwrite: true` to replace it)"));
                    }
                    _ => {}
                }
                from_server(conn.rename(&from, &to, there.is_some()))?;
                Ok(Value::Null)
            }
            Op::Remove(path) => {
                let conn = self.sftp_conn(i)?;
                let st = from_server(conn.stat(&path))?.ok_or_else(|| format!("{method}: {path}: nothing is there"))?;
                from_server(conn.remove(&path, st.dir))?;
                Ok(Value::Null)
            }
            Op::Upload { file, size, to, overwrite } => {
                // no more than the file as it was when it was opened, and only if it stayed so
                let mut file = AsOpened::new(file, size);
                let sent = self.sftp_transfer(method, size, |ctx, tick| {
                    ctx.sftp_conn(i)?.upload(&mut file, &to, overwrite, tick).map_err(|e| format!("{method} {to}: {}", server_text(&e)))
                });
                // (a read that fails stops the upload before the server puts anything at `to`)
                if file.changed {
                    return Err(format!("{method} {to}: the file changed while it was sent; nothing on the server was replaced: send it again"));
                }
                let n = sent?;
                if n != size {
                    return Err(format!(
                        "{method} {to}: the file changed while it was sent ({n} of {size} bytes went); what is on the server is not the file: send it again"
                    ));
                }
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
            // (`\` too: a server that reads it as a separator would see `sub\..\..` leave the folder)
            if path.split(['/', '\\']).any(|part| part == "..") {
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
        let joined = if path.starts_with('/') || spec.base.is_empty() {
            path.to_string()
        } else if base.is_empty() {
            format!("/{path}")
        } else {
            format!("{base}/{path}")
        };
        if joined.len() > MAX_REMOTE_PATH {
            return Err(format!(
                "{method}: with the server's folder {} the path ({} bytes) is longer than {MAX_REMOTE_PATH} bytes",
                spec.base,
                joined.len()
            ));
        }
        Ok(joined)
    }

    /// A saved server's folder itself is never removed nor renamed by a plug-in (it is the user's).
    fn not_the_saved_folder(spec: &Spec, method: &str, path: &str) -> Result<(), String> {
        if spec.confined && normal(path) == normal(&spec.base) {
            return Err(format!("{method}: {path}: the saved server's folder itself stays as it is"));
        }
        Ok(())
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
                let record = SavedRecord::of(&saved).ok_or_else(|| format!("{method}: the saved server {name:?} has no usable host"))?;
                if !self.perms.allows_sftp(&record.host) {
                    // its host isn't told: the plug-in may not reach it
                    return Err(match self.askable_sftp(&record.host) {
                        Some(h) => format!("{method}: the saved server {name:?}: {}", self.refuse(Request::value(Group::Sftp, h))),
                        None => format!("{method}: the saved server {name:?} is not on one of the `sftp` hosts this plug-in asks for"),
                    });
                }
                // its login is the user's: lent by name
                let r = Request::value(Group::SavedServer, lent.clone());
                if !self.perms.holds(&r) {
                    return Err(format!("{method}: the saved server {name:?}: {}", self.refuse(r)));
                }
                if record.base.len() > MAX_REMOTE_PATH || record.base.contains(['\0', '\n', '\r']) {
                    return Err(format!(
                        "{method}: the saved server {name:?} has a folder that isn't a remote path (at most {MAX_REMOTE_PATH} bytes, no NUL or line breaks)"
                    ));
                }
                Spec {
                    key: record.key(&lent),
                    host: record.host,
                    port: record.port,
                    user: record.user,
                    confined: !record.base.is_empty(),
                    base: record.base,
                    saved_pin: record.pin,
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
                // (a list, never text joined with separators a user name or folder could hold)
                let key = json!([user, host, port, base, how]).to_string();
                Spec { key, host, port, user, base, saved_pin: None, confined: false, login }
            }
            _ => return Err(format!("{method}: missing `server` (a saved upload server's name, or {{host, port?, user, …}})")),
        };
        if !matches!(spec.login, LoginSpec::Saved(_)) && !self.perms.allows_sftp(&spec.host) {
            return Err(match self.askable_sftp(&spec.host) {
                Some(h) => format!("{}: {}", spec.host, self.refuse(Request::value(Group::Sftp, h))),
                None => format!("{}: not one of the `sftp` hosts this plug-in asks for", spec.host),
            });
        }
        Ok(spec)
    }

    /// The `sftp` host pattern of the manifest's request that would let the plug-in reach `host`
    /// once the user allows it (`None`: no pattern asked for does).
    fn askable_sftp(&self, host: &str) -> Option<String> {
        self.askable.sftp.iter().find(|h| Permissions { sftp: vec![(*h).clone()], ..Default::default() }.allows_sftp(host)).cloned()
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
                // changed since this call looked (its login must go with the user, folder and pinned key it was checked with)
                let now = saved_server_value(name).zip(SavedRecord::of(&saved)).map(|(lent, record)| record.key(&lent));
                if now.as_deref() != Some(spec.key.as_str()) {
                    return Err(format!("{method}: the saved server {name:?} changed while the call ran; try again"));
                }
                let login = saved.login.ok_or_else(|| format!("{method}: the saved server {name:?} has no login"))?;
                // (what the call's answers and log hide, as the plug-in's own secrets are)
                match &login {
                    SftpLogin::Password(p) => crate::context::remember_secret(self.seen_secrets, p),
                    SftpLogin::Key { passphrase: Some(p), .. } => crate::context::remember_secret(self.seen_secrets, p),
                    SftpLogin::Key { .. } => {}
                }
                login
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
            Err(SftpOpenError::Failed(e)) => Err(format!("{method} {}: {}", spec.host, server_text(&e))),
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
        let (job, stop) = (self.job, crate::context::Stopper::new(self.job, self.stop, self.deadline));
        let mut shown: Option<std::time::Instant> = None;
        let mut tick = |done: u64| {
            if let Some(j) = job
                && shown.is_none_or(|t| t.elapsed() >= COPY_TICK)
            {
                j.progress(done, total, JobUnit::Bytes);
                shown = Some(std::time::Instant::now());
            }
            !stop.should_stop()
        };
        let started = std::time::Instant::now();
        let r = run(self, &mut tick);
        self.sftp_pause(started);
        if let Some(halt) = stop.halted(r.is_err()) {
            return Err(format!("{method}: {}", crate::context::stopped(halt)));
        }
        if stop.out_of_time() && r.is_err() {
            return Err(format!("{method}: {}", crate::context::budget_ran_out("transfer")));
        }
        r
    }

    /// `sftp.download`, checked: remote `from` streamed into `to` → `{size}`; nothing is left at
    /// `to` unless it all came.
    fn sftp_download(&mut self, i: usize, from: &str, to: &std::path::Path, overwrite: bool) -> Result<Value, String> {
        const M: &str = "sftp.download";
        let st = from_server(self.sftp_conn(i)?.stat(from))?.ok_or_else(|| format!("{M}: {from}: nothing is there"))?;
        if st.dir {
            return Err(format!("{M}: {from}: a folder, not a file"));
        }
        let mut w = crate::safe_io::ChunkedWrite::begin(to, overwrite).map_err(|e| format!("{M}: {}: {e}", to.display()))?;
        let got = self.sftp_transfer(M, st.size, |ctx, tick| {
            ctx.sftp_conn(i)?.download(from, &mut ToFile { to: &mut w, left: st.size }, tick).map_err(|e| format!("{M} {from}: {}", server_text(&e)))
        })?;
        // (dropping `w` removes what came: nothing is left at `to` unless it is the file)
        if got != st.size {
            return Err(format!("{M}: {from}: {got} bytes came, but the server said the file has {}; nothing was saved", st.size));
        }
        let n = w.finish().map_err(|e| format!("{M}: {}: {e}", to.display()))?;
        Ok(json!({"size": n}))
    }
}

/// A file being sent, as it was when it was opened: reading gives at most the `size` bytes it had,
/// and fails when it turns out shorter, or longer or written since once they are all read.
struct AsOpened {
    file: std::fs::File,
    size: u64,
    left: u64,
    modified: Option<std::time::SystemTime>,
    changed: bool,
}

impl AsOpened {
    fn new(file: std::fs::File, size: u64) -> Self {
        let modified = file.metadata().ok().and_then(|m| m.modified().ok());
        Self { file, size, left: size, modified, changed: false }
    }

    fn fail(&mut self) -> std::io::Error {
        self.changed = true;
        std::io::Error::other("the file changed while it was sent")
    }
}

impl Read for AsOpened {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let want = usize::try_from(self.left).unwrap_or(usize::MAX).min(buf.len());
        let n = match buf.get_mut(..want) {
            Some(part) => self.file.read(part)?,
            None => 0,
        };
        if n == 0 && want > 0 {
            return Err(self.fail());
        }
        self.left = self.left.saturating_sub(n as u64);
        // with the last bytes (or an empty file's first read), before the sender takes them
        if self.left == 0 && !self.file.metadata().is_ok_and(|m| m.len() == self.size && m.modified().ok() == self.modified) {
            return Err(self.fail());
        }
        Ok(n)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The host name this file accepts is the one a manifest's `sftp` pattern can name: one rule,
    /// kept in `permissions` (`valid_host_pattern`).
    #[test]
    fn a_host_name_is_what_a_manifest_host_pattern_can_name() {
        let hosts = [
            "files.example.org",
            "a",
            "A.Example.Org",
            " files.example.org ",
            "127.0.0.1",
            "a-b.c",
            "",
            ".",
            ".a",
            "a.",
            "a b",
            "a_b",
            "a/b",
            "a:22",
            "[::1]",
            "f\u{fc}r.example.org",
            "a\0b",
            // read as an IPv4 address by the resolver, but no grant spells a host that way
            "127.1",
            "0x7f000001",
            "2130706433",
            "a.127",
        ];
        for h in hosts.iter().map(|h| h.to_string()).chain([format!("{}.org", "a".repeat(249)), "a".repeat(253), "a".repeat(254)]) {
            let pattern = Permissions { sftp: vec![h.trim().to_ascii_lowercase()], ..Default::default() };
            assert_eq!(host_name(&h).is_some(), pattern.validate().is_ok(), "{h:?}");
        }
        assert_eq!(host_name(" Files.Example.ORG ").as_deref(), Some("files.example.org"));
    }

    /// The file sent is the file as it was opened: a longer, shorter or rewritten one fails before
    /// its last bytes are handed over.
    #[test]
    fn a_file_that_changes_under_an_upload_fails_the_read() {
        let dir = lcc_testkit::TempDir::new("lc-plugins-sftp-as-opened");
        let path = dir.join("f.bin");
        let open = || {
            std::fs::write(&path, b"0123456789").unwrap();
            AsOpened::new(std::fs::File::open(&path).unwrap(), 10)
        };
        let sent = |f: &mut AsOpened| {
            let mut all = Vec::new();
            f.read_to_end(&mut all).map(|_| all)
        };
        let mut same = open();
        assert_eq!(sent(&mut same).unwrap(), b"0123456789");
        assert!(!same.changed);
        let writer = || std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let mut grown = open();
        writer().set_len(11).unwrap();
        assert!(sent(&mut grown).is_err() && grown.changed, "longer");
        let mut shrunk = open();
        writer().set_len(9).unwrap();
        assert!(sent(&mut shrunk).is_err() && shrunk.changed, "shorter");
        let mut rewritten = open();
        writer().set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
        assert!(sent(&mut rewritten).is_err() && rewritten.changed, "written since, same size");
        // an empty file that is written to after it was opened
        std::fs::write(&path, b"").unwrap();
        let mut empty = AsOpened::new(std::fs::File::open(&path).unwrap(), 0);
        writer().set_len(1).unwrap();
        assert!(sent(&mut empty).is_err() && empty.changed, "no longer empty");
    }

    /// A remote path is 1 to [`MAX_REMOTE_PATH`] bytes with no NUL, newline or return.
    #[test]
    fn a_remote_path_is_bounded_and_one_line() {
        let ok = |s: &str| remote_text(&json!({"path": s}), "sftp.stat", "path").is_ok();
        assert!(ok("a") && ok(&"x".repeat(MAX_REMOTE_PATH - 1)) && ok(&"x".repeat(MAX_REMOTE_PATH)));
        assert!(!ok("") && !ok(&"x".repeat(MAX_REMOTE_PATH + 1)));
        assert!(!ok("a\0b") && !ok("a\nb") && !ok("a\rb"));
    }

    /// What a server writes is one line of at most [`MAX_SERVER_TEXT`] characters when it is passed on.
    #[test]
    fn server_text_is_one_bounded_line() {
        assert_eq!(server_text("ok"), "ok");
        assert_eq!(server_text("a\nb\r\tc\u{0}"), "a b  c ");
        let at = "x".repeat(MAX_SERVER_TEXT);
        assert_eq!(server_text(&at), at, "exactly the cap is kept whole");
        assert_eq!(server_text(&format!("{at}y")), format!("{at}…"), "one more is cut, and says so");
        // by characters, never inside one
        let wide = "\u{e9}".repeat(MAX_SERVER_TEXT + 1);
        assert_eq!(server_text(&wide).chars().count(), MAX_SERVER_TEXT + 1);
    }

    #[test]
    fn a_listed_name_is_a_file_name_or_it_is_not() {
        for ok in ["a", "a b", "..x", "x..", ".hidden", "back\\slash", "x\ny", "\u{e9}"] {
            assert!(file_name_ok(ok), "{ok:?}");
        }
        for bad in ["", ".", "..", "a/b", "/", "/a", "a/", "x\0y"] {
            assert!(!file_name_ok(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_folder_is_compared_by_its_parts() {
        for (path, want) in [
            ("/srv/www", "/srv/www"),
            ("/srv/www/", "/srv/www"),
            ("/srv//www/./", "/srv/www"),
            ("srv/www", "srv/www"),
            ("./srv/www/.", "srv/www"),
            ("/", "/"),
            ("", ""),
            (".", ""),
            ("/.", "/"),
        ] {
            assert_eq!(normal(path), want, "{path:?}");
        }
    }
}
