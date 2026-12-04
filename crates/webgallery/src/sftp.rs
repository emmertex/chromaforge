//! SFTP (pure Rust: russh + russh-sftp, ring crypto backend): a generated site's upload, the
//! SFTP publish service, and the plug-ins' `sftp.*` host calls.
//!
//! [`Session`] is one logged-in connection, used from a plain (blocking) thread: it keeps its own
//! small runtime, so the caller can hold it across many operations (a plug-in call holds one for
//! as long as the call runs) and stream files through it ([`Session::upload`],
//! [`Session::download`]) without holding them in memory. [`upload`], [`check`] and [`remove`]
//! are one-shot helpers on top of it.
//!
//! Host keys are pinned: the server's key is checked against the pinned fingerprints during the
//! key exchange, before any credential is sent. With no pinned key the connection is refused (the
//! error names the fingerprint, see [`host_key`]) so the user can confirm it and pin it; a
//! different key refuses the connection too (the error names both fingerprints).

use std::io::{Read, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use russh::client;
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh_sftp::client::{RawSftpSession, SftpSession};
use russh_sftp::protocol::{OpenFlags, Packet, StatusCode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub use crate::settings::Server;

/// How to authenticate.
#[derive(Clone)]
pub enum Auth {
    Password(String),
    /// A private key's text (OpenSSH / PEM) and its passphrase.
    Key {
        pem: String,
        passphrase: Option<String>,
    },
}

/// What an upload did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uploaded {
    pub files: usize,
    pub bytes: u64,
    /// The server's host key fingerprint (store it in the preset).
    pub fingerprint: String,
}

/// How many bytes a transfer moves between looks at its `progress`.
pub const CHUNK: usize = 256 * 1024;
/// The OpenSSH extension that renames over an existing file in one step.
const POSIX_RENAME: &str = "posix-rename@openssh.com";
/// Longest a folder listing may take, in seconds.
const LIST_TIMEOUT: u64 = 60;
/// Most READDIR answers one listing reads (a server that never says "end" is stopped here).
const LIST_BATCHES: usize = 4096;

struct Handler {
    /// The pinned fingerprints (none: every key is refused).
    known: Vec<String>,
    seen: Arc<Mutex<String>>,
}

impl client::Handler for Handler {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let fp = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256).to_string(),
            PublicKeyOrCertificate::Certificate(c) => c.public_key().fingerprint(HashAlg::Sha256).to_string(),
        };
        // nothing pinned: refuse, never authenticate to a key the user has not confirmed
        let ok = self.known.contains(&fp);
        *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = fp;
        Ok(ok)
    }
}

/// Joins a remote folder and a site-relative path (`/` separators; `..` and empty parts dropped).
pub fn remote_path(base: &str, rel: &str) -> String {
    let parts = base.split('/').chain(rel.split('/')).filter(|p| !p.is_empty() && *p != "." && *p != "..");
    let joined = parts.collect::<Vec<_>>().join("/");
    if base.starts_with('/') { format!("/{joined}") } else { joined }
}

/// The folders (outermost first) that must exist for `files` under `base`.
pub fn folders(base: &str, files: &[(String, Vec<u8>)]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |p: String| {
        if !p.is_empty() && p != "/" && !out.contains(&p) {
            out.push(p);
        }
    };
    let root = remote_path(base, "");
    let mut acc = String::new();
    for part in root.split('/') {
        if part.is_empty() {
            acc.push('/');
            continue;
        }
        acc = if acc.is_empty() || acc.ends_with('/') { format!("{acc}{part}") } else { format!("{acc}/{part}") };
        add(acc.clone());
    }
    for (rel, _) in files {
        let mut parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty() && *p != "." && *p != "..").collect();
        parts.pop();
        let mut sub = String::new();
        for p in parts {
            sub = if sub.is_empty() { p.to_string() } else { format!("{sub}/{p}") };
            add(remote_path(base, &sub));
        }
    }
    out
}

/// Why [`Session::connect`] got no session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectError {
    /// Nothing is pinned for the server: its key is `fingerprint`, for the user to confirm.
    Untrusted { host: String, fingerprint: String },
    /// The server's key is `fingerprint`, none of the pinned ones (`expected`).
    Changed { host: String, expected: Vec<String>, fingerprint: String },
    /// Anything else (unreachable, timed out, the login rejected, no SFTP).
    Failed(String),
}

impl ConnectError {
    /// The server's host key fingerprint, when the key is what stopped the connection.
    pub fn fingerprint(&self) -> Option<&str> {
        match self {
            ConnectError::Untrusted { fingerprint, .. } | ConnectError::Changed { fingerprint, .. } => Some(fingerprint),
            ConnectError::Failed(_) => None,
        }
    }
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectError::Untrusted { host, fingerprint } => write!(
                f,
                "the host key of {host} is not trusted yet; its fingerprint is {fingerprint}. Check it with the server's administrator, then confirm it to upload."
            ),
            ConnectError::Changed { host, expected, fingerprint } => write!(
                f,
                "the host key of {host} changed (expected {}, got {fingerprint}); refusing to connect. If the server was reinstalled, clear the stored fingerprint.",
                expected.join(" or ")
            ),
            ConnectError::Failed(e) => f.write_str(e),
        }
    }
}

impl From<ConnectError> for String {
    fn from(e: ConnectError) -> String {
        e.to_string()
    }
}

/// What [`Session::stat`] and [`Session::list`] tell of a remote file or folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stat {
    pub dir: bool,
    /// Its size in bytes (0 for a folder).
    pub size: u64,
    /// When it last changed, in seconds since 1970 (none: the server didn't say).
    pub mtime: Option<i64>,
}

/// One entry of a remote folder ([`Session::list`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub stat: Stat,
}

fn stat_of(a: &russh_sftp::protocol::FileAttributes) -> Stat {
    let dir = a.is_dir();
    Stat { dir, size: if dir { 0 } else { a.len() }, mtime: a.mtime.map(i64::from) }
}

fn missing(e: &russh_sftp::client::error::Error) -> bool {
    matches!(e, russh_sftp::client::error::Error::Status(s) if s.status_code == StatusCode::NoSuchFile)
}

/// Connects to `server` without logging in and returns its host key's SHA-256 fingerprint, for the
/// user to confirm before it is pinned. Sends no credentials.
pub fn host_key(server: &Server) -> Result<String, String> {
    if server.host.trim().is_empty() {
        return Err("the upload server needs a host".into());
    }
    let rt = runtime()?;
    rt.block_on(async {
        let seen = Arc::new(Mutex::new(String::new()));
        // nothing pinned: the key is recorded, then the handshake is refused
        let handler = Handler { known: Vec::new(), seen: seen.clone() };
        let config = Arc::new(client::Config { inactivity_timeout: Some(Duration::from_secs(60)), ..client::Config::default() });
        let port = if server.port == 0 { 22 } else { server.port };
        let host = server.host.trim();
        match tokio::time::timeout(Duration::from_secs(30), client::connect(config, (host, port), handler)).await {
            Err(_) => return Err(format!("connecting to {host}:{port} timed out")),
            Ok(Ok(s)) => {
                let _ = s.disconnect(russh::Disconnect::ByApplication, "", "en").await;
            }
            Ok(Err(_)) => {}
        }
        let fp = seen.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if fp.is_empty() { Err(format!("cannot connect to {host}:{port}")) } else { Ok(fp) }
    })
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("cannot start the connection: {e}"))
}

/// Uploads `files` (site-relative path, bytes) to `server`. `progress(done, total)` returning false
/// cancels between files.
pub fn upload(server: &Server, auth: Auth, files: &[(String, Vec<u8>)], progress: &mut dyn FnMut(usize, usize) -> bool) -> Result<Uploaded, String> {
    let session = Session::connect(server, auth)?;
    for dir in folders(&server.path, files) {
        if session.stat(&dir)?.is_none() {
            session.mkdir(&dir)?;
        }
    }
    let total = files.len();
    let mut bytes = 0u64;
    for (i, (rel, data)) in files.iter().enumerate() {
        if !progress(i, total) {
            return Err("upload cancelled".into());
        }
        let path = remote_path(&server.path, rel);
        session.write(&path, data)?;
        bytes = bytes.saturating_add(data.len() as u64);
    }
    progress(total, total);
    let fingerprint = session.fingerprint().to_string();
    session.close();
    Ok(Uploaded { files: total, bytes, fingerprint })
}

/// Logs in to `server` and leaves without touching any file, so a caller about to spend minutes
/// rendering what it will upload learns first that the server is unreachable, its host key isn't
/// confirmed, the login is rejected or it has no SFTP. The errors are the upload's own.
pub fn check(server: &Server, auth: Auth) -> Result<(), String> {
    Session::connect(server, auth)?.close();
    Ok(())
}

/// Deletes the files at `rels` (relative to the server's folder); one already gone is not an
/// error. Returns the server's host key fingerprint.
pub fn remove(server: &Server, auth: Auth, rels: &[String]) -> Result<String, String> {
    let session = Session::connect(server, auth)?;
    for rel in rels {
        let path = remote_path(&server.path, rel);
        if session.stat(&path)?.is_some() {
            session.remove_file(&path)?;
        }
    }
    let fp = session.fingerprint().to_string();
    session.close();
    Ok(fp)
}

/// A logged-in SFTP connection, used from a blocking thread (it runs its own single-threaded
/// runtime, driven only while one of its methods runs). Dropping it closes the connection.
///
/// Paths are the server's: absolute, or relative to the folder the login starts in.
pub struct Session {
    rt: tokio::runtime::Runtime,
    session: Option<client::Handle<Handler>>,
    sftp: Option<SftpSession>,
    /// A second SFTP channel for what [`SftpSession`] can't do (a listing read a batch at a time,
    /// `posix-rename`), opened the first time it is needed; with whether the server offers
    /// `posix-rename`.
    raw: Mutex<Option<(Arc<RawSftpSession>, bool)>>,
    fingerprint: String,
}

impl Session {
    /// Logs in to `server` with its own pinned key (`known_fingerprint`), as [`Session::connect_pinned`].
    pub fn connect(server: &Server, auth: Auth) -> Result<Session, ConnectError> {
        let pin = server.known_fingerprint.trim();
        let pins: Vec<String> = if pin.is_empty() { Vec::new() } else { vec![pin.to_string()] };
        Session::connect_pinned(server, auth, &pins)
    }

    /// Logs in to `server` (its `host`, `port` and `user`; `known_fingerprint` ignored) when its
    /// host key is one of `pins`; otherwise no credential is sent and the error names the key.
    /// Gives up after 30 seconds without an answer.
    pub fn connect_pinned(server: &Server, auth: Auth, pins: &[String]) -> Result<Session, ConnectError> {
        if server.host.trim().is_empty() || server.user.trim().is_empty() {
            return Err(ConnectError::Failed("the upload server needs a host and a user name".into()));
        }
        let rt = runtime().map_err(ConnectError::Failed)?;
        let pins: Vec<String> = pins.iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
        let (session, sftp, fingerprint) = rt.block_on(open(server, auth, pins))?;
        Ok(Session { rt, session: Some(session), sftp: Some(sftp), raw: Mutex::new(None), fingerprint })
    }

    /// The server's host key fingerprint (`SHA256:…`).
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Whether the connection is gone (the server hung up, or it timed out): a new one is needed.
    pub fn is_closed(&self) -> bool {
        self.session.as_ref().is_none_or(client::Handle::is_closed)
    }

    fn sftp(&self) -> Result<&SftpSession, String> {
        self.sftp.as_ref().ok_or_else(|| "the SFTP connection is closed".to_string())
    }

    /// The file or folder at `path`; none when nothing is there.
    pub fn stat(&self, path: &str) -> Result<Option<Stat>, String> {
        let sftp = self.sftp()?;
        match self.rt.block_on(sftp.metadata(path)) {
            Ok(a) => Ok(Some(stat_of(&a))),
            Err(e) if missing(&e) => Ok(None),
            Err(e) => Err(format!("cannot look at {path}: {e}")),
        }
    }

    /// The second SFTP channel ([`Session::raw`]), opened now when it isn't yet.
    fn raw(&self) -> Result<(Arc<RawSftpSession>, bool), String> {
        let mut slot = self.raw.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((raw, posix)) = slot.as_ref() {
            return Ok((raw.clone(), *posix));
        }
        let session = self.session.as_ref().ok_or_else(|| "the SFTP connection is closed".to_string())?;
        let open = async {
            let channel = session.channel_open_session().await.map_err(|e| format!("cannot open an SFTP channel: {e}"))?;
            channel.request_subsystem(true, "sftp").await.map_err(|e| format!("the server offers no SFTP: {e}"))?;
            let raw = RawSftpSession::new(channel.into_stream());
            raw.set_timeout(30);
            let version = raw.init().await.map_err(|e| format!("cannot start SFTP: {e}"))?;
            let posix = version.extensions.get(POSIX_RENAME).is_some_and(|v| v == "1");
            Ok::<_, String>((Arc::new(raw), posix))
        };
        let opened = self
            .rt
            .block_on(async { tokio::time::timeout(Duration::from_secs(30), open).await })
            .map_err(|_| "opening an SFTP channel timed out".to_string())??;
        *slot = Some(opened.clone());
        Ok(opened)
    }

    /// The entries of folder `path` (without `.` and `..`), sorted by name, at most `max` of them.
    /// A folder with more is cut short after the first `max` the server sends (in its order, not
    /// by name); a server that keeps sending, or takes longer than a minute, is stopped.
    pub fn list(&self, path: &str, max: usize) -> Result<Vec<Entry>, String> {
        let (raw, _) = self.raw()?;
        let read = async {
            let handle = raw.opendir(path).await.map_err(|e| format!("cannot list {path}: {e}"))?.handle;
            let mut out: Vec<Entry> = Vec::new();
            let mut r = Ok(());
            for _ in 0..LIST_BATCHES {
                if out.len() >= max {
                    break;
                }
                match raw.readdir(handle.as_str()).await {
                    Ok(name) => {
                        let room = max.saturating_sub(out.len());
                        let batch = name.files.into_iter().filter(|f| f.filename != "." && f.filename != "..").take(room);
                        out.extend(batch.map(|f| Entry { stat: stat_of(&f.attrs), name: f.filename }));
                    }
                    Err(russh_sftp::client::error::Error::Status(s)) if s.status_code == StatusCode::Eof => break,
                    Err(e) => {
                        r = Err(format!("cannot list {path}: {e}"));
                        break;
                    }
                }
            }
            let _ = raw.close(handle).await;
            r.map(|()| out)
        };
        let mut out = self
            .rt
            .block_on(async { tokio::time::timeout(Duration::from_secs(LIST_TIMEOUT), read).await })
            .map_err(|_| format!("listing {path} took longer than {LIST_TIMEOUT} seconds"))??;
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Makes folder `path` (its parent must exist).
    pub fn mkdir(&self, path: &str) -> Result<(), String> {
        let sftp = self.sftp()?;
        self.rt.block_on(sftp.create_dir(path)).map_err(|e| format!("cannot create {path}: {e}"))
    }

    /// Renames `from` to `to` (most servers refuse when something is at `to`).
    pub fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        let sftp = self.sftp()?;
        self.rt.block_on(sftp.rename(from, to)).map_err(|e| format!("cannot rename {from} to {to}: {e}"))
    }

    /// Renames file `from` to `to`, replacing a file at `to` (never a folder) without a moment
    /// where neither is there: in one step where the server offers `posix-rename`; otherwise a
    /// plain rename, and when that is refused because of the file at `to`, that file is first
    /// moved aside (`.<name>.old-<n>`), then deleted once `from` is in its place, or put back
    /// when it can't be. An error says where each file is.
    pub fn replace(&self, from: &str, to: &str) -> Result<(), String> {
        let sftp = self.sftp()?;
        let failed = |e: &dyn std::fmt::Display| format!("cannot rename {from} to {to}: {e}");
        if let Ok((raw, true)) = self.raw() {
            // the request's data is two strings, as hardlink@openssh.com's
            let data: Vec<u8> = russh_sftp::extensions::HardlinkExtension { oldpath: from.to_string(), newpath: to.to_string() }
                .try_into()
                .map_err(|e| failed(&e))?;
            return match self.rt.block_on(raw.extended(POSIX_RENAME, data)) {
                Ok(Packet::Status(s)) if s.status_code == StatusCode::Ok => Ok(()),
                Ok(Packet::Status(s)) => Err(failed(&s.error_message)),
                Ok(_) => Err(failed(&"the server gave an unexpected answer")),
                Err(e) => Err(failed(&e)),
            };
        }
        let first = match self.rt.block_on(sftp.rename(from, to)) {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        match self.stat(to)? {
            None => return Err(failed(&first)),
            Some(s) if s.dir => return Err(format!("{to}: a folder is there")),
            Some(_) => {}
        }
        let (dir, name) = split_remote(to).ok_or_else(|| format!("{to}: not a file's path"))?;
        let aside = format!("{dir}.{name}.old-{}", unique());
        self.rt.block_on(sftp.rename(to, aside.as_str())).map_err(|e| format!("cannot replace {to}: {e}"))?;
        match self.rt.block_on(sftp.rename(from, to)) {
            Ok(()) => {
                // the old file is no longer needed; one left behind is only a stray file
                let _ = self.rt.block_on(sftp.remove_file(aside.as_str()));
                Ok(())
            }
            Err(e) => match self.rt.block_on(sftp.rename(aside.as_str(), to)) {
                Ok(()) => Err(format!("{} ({to} is unchanged)", failed(&e))),
                Err(_) => Err(format!("{}; the file that was at {to} is now at {aside}", failed(&e))),
            },
        }
    }

    /// Deletes file `path`.
    pub fn remove_file(&self, path: &str) -> Result<(), String> {
        let sftp = self.sftp()?;
        self.rt.block_on(sftp.remove_file(path)).map_err(|e| format!("cannot delete {path}: {e}"))
    }

    /// Deletes folder `path`, which must be empty.
    pub fn remove_dir(&self, path: &str) -> Result<(), String> {
        let sftp = self.sftp()?;
        self.rt.block_on(sftp.remove_dir(path)).map_err(|e| format!("cannot delete {path}: {e}"))
    }

    /// Writes `data` as file `path`, replacing what is there.
    pub fn write(&self, path: &str, data: &[u8]) -> Result<(), String> {
        let sftp = self.sftp()?;
        self.rt
            .block_on(async {
                let mut f = sftp.create(path).await.map_err(|e| e.to_string())?;
                f.write_all(data).await.map_err(|e| e.to_string())?;
                f.shutdown().await.map_err(|e| e.to_string())
            })
            .map_err(|e| format!("cannot write {path}: {e}"))
    }

    /// Streams `from` into file `to`: into a temporary file beside it (`.<name>.part-<n>`), then
    /// renamed to `to`, so `to` never holds half a file. With something at `to` already, an error
    /// unless `overwrite` (then the file there is replaced as [`Session::replace`] does, never
    /// lost). `progress(bytes sent)` is asked every [`CHUNK`]; `false` stops the upload
    /// ("cancelled") and deletes the temporary file. When the finished upload can't be put at
    /// `to`, it is kept at its temporary name, which the error gives. → the bytes sent.
    pub fn upload(&self, from: &mut dyn Read, to: &str, overwrite: bool, progress: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        let sftp = self.sftp()?;
        let (dir, name) = split_remote(to).ok_or_else(|| format!("{to}: not a file's path"))?;
        if !overwrite && self.stat(to)?.is_some() {
            return Err(format!("{to}: something is there already (give `overwrite: true` to replace it)"));
        }
        let part = format!("{dir}.{name}.part-{}", unique());
        let sent = self.rt.block_on(async {
            let mut f = sftp
                .open_with_flags(part.as_str(), OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE | OpenFlags::EXCLUDE)
                .await
                .map_err(|e| format!("cannot write {part}: {e}"))?;
            let mut buf = vec![0u8; CHUNK];
            let mut sent = 0u64;
            let r: Result<u64, String> = async {
                loop {
                    if !progress(sent) {
                        return Err("cancelled".to_string());
                    }
                    let n = from.read(&mut buf).map_err(|e| format!("cannot read the file to upload: {e}"))?;
                    if n == 0 {
                        break;
                    }
                    let chunk = buf.get(..n).unwrap_or_default();
                    f.write_all(chunk).await.map_err(|e| format!("cannot write {to}: {e}"))?;
                    sent = sent.saturating_add(n as u64);
                }
                f.shutdown().await.map_err(|e| format!("cannot write {to}: {e}"))?;
                Ok(sent)
            }
            .await;
            if r.is_err() {
                let _ = f.shutdown().await;
                let _ = sftp.remove_file(part.as_str()).await;
            }
            r
        })?;
        let placed = if overwrite { self.replace(&part, to) } else { self.rename(&part, to) };
        if let Err(e) = placed {
            // kept: it may be the only copy of what was sent
            return Err(format!("{e}; the upload is kept at {part}"));
        }
        progress(sent);
        Ok(sent)
    }

    /// Streams file `from` into `to`. `progress(bytes received)` is asked every [`CHUNK`] or so;
    /// `false` stops it ("cancelled"). → the bytes received.
    pub fn download(&self, from: &str, to: &mut dyn Write, progress: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        let sftp = self.sftp()?;
        self.rt.block_on(async {
            match sftp.metadata(from).await {
                Ok(a) if a.is_dir() => return Err(format!("{from}: a folder, not a file")),
                Ok(_) => {}
                Err(e) => return Err(format!("cannot read {from}: {e}")),
            }
            let mut f = sftp.open(from).await.map_err(|e| format!("cannot read {from}: {e}"))?;
            let mut buf = vec![0u8; CHUNK];
            let mut got = 0u64;
            let r = loop {
                if !progress(got) {
                    break Err("cancelled".to_string());
                }
                let n = match f.read(&mut buf).await {
                    Ok(n) => n,
                    Err(e) => break Err(format!("cannot read {from}: {e}")),
                };
                if n == 0 {
                    break Ok(got);
                }
                if let Err(e) = to.write_all(buf.get(..n).unwrap_or_default()) {
                    break Err(format!("cannot save {from}: {e}"));
                }
                got = got.saturating_add(n as u64);
            };
            let _ = f.shutdown().await;
            r
        })
    }

    /// Closes the connection (as dropping it does).
    pub fn close(self) {}
}

impl Drop for Session {
    fn drop(&mut self) {
        let (sftp, session) = (self.sftp.take(), self.session.take());
        let raw = self.raw.get_mut().unwrap_or_else(PoisonError::into_inner).take();
        self.rt.block_on(async {
            let bye = async {
                if let Some((raw, _)) = raw {
                    let _ = raw.close_session();
                }
                if let Some(sftp) = sftp {
                    let _ = sftp.close().await;
                }
                if let Some(session) = session {
                    let _ = session.disconnect(russh::Disconnect::ByApplication, "", "en").await;
                }
            };
            let _ = tokio::time::timeout(Duration::from_secs(2), bye).await;
        });
    }
}

/// A name part no other upload or replacement made now shares: the process and a clock reading.
fn unique() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    format!("{}-{nanos:08x}", std::process::id())
}

/// `path` split into its folder (with its trailing `/`, or empty) and its last name; none for a
/// path that names no file (empty, `.`, `..`, or ending in `/`).
fn split_remote(path: &str) -> Option<(&str, &str)> {
    let at = path.rfind('/').map_or(0, |i| i + 1);
    let (dir, name) = (path.get(..at)?, path.get(at..)?);
    (!name.is_empty() && name != "." && name != "..").then_some((dir, name))
}

async fn open(server: &Server, auth: Auth, pins: Vec<String>) -> Result<(client::Handle<Handler>, SftpSession, String), ConnectError> {
    let seen = Arc::new(Mutex::new(String::new()));
    let pinned = !pins.is_empty();
    let handler = Handler { known: pins.clone(), seen: seen.clone() };
    let config = Arc::new(client::Config { inactivity_timeout: Some(Duration::from_secs(300)), ..client::Config::default() });
    let port = if server.port == 0 { 22 } else { server.port };
    let host = server.host.trim();
    let fingerprint = || seen.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let failed = |m: String| ConnectError::Failed(m);
    let connect = tokio::time::timeout(Duration::from_secs(30), client::connect(config, (host, port), handler)).await;
    let mut session = match connect {
        Err(_) => return Err(failed(format!("connecting to {host}:{port} timed out"))),
        Ok(Err(e)) => {
            let fp = fingerprint();
            if !pinned && !fp.is_empty() {
                return Err(ConnectError::Untrusted { host: host.to_string(), fingerprint: fp });
            }
            if pinned && !fp.is_empty() && !pins.contains(&fp) {
                return Err(ConnectError::Changed { host: host.to_string(), expected: pins, fingerprint: fp });
            }
            return Err(failed(format!("cannot connect to {host}:{port}: {e}")));
        }
        Ok(Ok(s)) => s,
    };
    let user = server.user.trim();
    let login = async {
        let ok = match auth {
            Auth::Password(p) => session.authenticate_password(user, p).await.map_err(|e| format!("login failed: {e}"))?.success(),
            Auth::Key { pem, passphrase } => {
                let key = russh::keys::decode_secret_key(&pem, passphrase.as_deref()).map_err(|e| format!("cannot read the private key: {e}"))?;
                let hash = session.best_supported_rsa_hash().await.map_err(|e| format!("login failed: {e}"))?.flatten();
                session
                    .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                    .await
                    .map_err(|e| format!("login failed: {e}"))?
                    .success()
            }
        };
        if !ok {
            return Err(format!("{host} rejected the login for {user}"));
        }
        let channel = session.channel_open_session().await.map_err(|e| format!("cannot open an SFTP channel: {e}"))?;
        channel.request_subsystem(true, "sftp").await.map_err(|e| format!("the server offers no SFTP: {e}"))?;
        SftpSession::new(channel.into_stream()).await.map_err(|e| format!("cannot start SFTP: {e}"))
    };
    let sftp = match tokio::time::timeout(Duration::from_secs(60), login).await {
        Ok(Ok(sftp)) => sftp,
        Ok(Err(e)) => {
            let _ = session.disconnect(russh::Disconnect::ByApplication, "", "en").await;
            return Err(failed(e));
        }
        Err(_) => return Err(failed(format!("logging in to {host}:{port} timed out"))),
    };
    Ok((session, sftp, fingerprint()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_paths_stay_under_the_base() {
        assert_eq!(remote_path("/var/www/g", "images/large/0001.jpg"), "/var/www/g/images/large/0001.jpg");
        assert_eq!(remote_path("site", "../../etc/passwd"), "site/etc/passwd");
        assert_eq!(remote_path("", "index.html"), "index.html");
        let files = vec![("index.html".to_string(), vec![]), ("images/large/1.jpg".to_string(), vec![]), ("images/thumb/1.jpg".to_string(), vec![])];
        assert_eq!(folders("/www/g", &files), vec!["/www", "/www/g", "/www/g/images", "/www/g/images/large", "/www/g/images/thumb"]);
        assert_eq!(folders("", &files), vec!["images", "images/large", "images/thumb"]);
    }

    #[test]
    fn a_missing_or_unreachable_host_is_an_error_not_a_hang() {
        // missing host is an error not a hang
        {
            let r = upload(&Server::default(), Auth::Password(String::new()), &[], &mut |_, _| true);
            assert!(r.unwrap_err().contains("host"));
        }
        // unreachable server is an error
        {
            // port 1 on localhost: nothing listens
            let s = Server { host: "127.0.0.1".into(), port: 1, user: "u".into(), ..Server::default() };
            assert!(upload(&s, Auth::Password("x".into()), &[], &mut |_, _| true).is_err());
        }
    }

    use std::sync::atomic::{AtomicUsize, Ordering};

    /// An SSH server on localhost that counts login attempts (and rejects them all).
    fn serve(logins: Arc<AtomicUsize>) -> (u16, String) {
        struct Ssh(Arc<AtomicUsize>);
        impl russh::server::Handler for Ssh {
            type Error = russh::Error;
            async fn auth_password(&mut self, _: &str, _: &str) -> Result<russh::server::Auth, Self::Error> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(russh::server::Auth::reject())
            }
        }
        let key = russh::keys::PrivateKey::from(russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[9u8; 32]));
        let fp = key.public_key().fingerprint(HashAlg::Sha256).to_string();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let config = Arc::new(russh::server::Config {
                    keys: vec![key],
                    auth_rejection_time: Duration::from_millis(1),
                    auth_rejection_time_initial: Some(Duration::ZERO),
                    ..Default::default()
                });
                loop {
                    let Ok((sock, _)) = listener.accept().await else { return };
                    let (config, logins) = (config.clone(), logins.clone());
                    tokio::spawn(async move {
                        if let Ok(s) = russh::server::run_stream(config, sock, Ssh(logins)).await {
                            let _ = s.await;
                        }
                    });
                }
            });
        });
        (port, fp)
    }

    fn server(port: u16, pin: &str) -> Server {
        Server { host: "127.0.0.1".into(), port, user: "u".into(), known_fingerprint: pin.into(), ..Server::default() }
    }

    #[test]
    fn an_unpinned_or_changed_host_key_is_refused_before_any_login() {
        // unpinned host key is refused before any login
        {
            let logins = Arc::new(AtomicUsize::new(0));
            let (port, fp) = serve(logins.clone());
            let e = upload(&server(port, ""), Auth::Password("secret".into()), &[], &mut |_, _| true).unwrap_err();
            assert!(e.contains(&fp) && e.contains("not trusted"), "{e}");
            assert!(remove(&server(port, ""), Auth::Password("secret".into()), &["a".into()]).is_err());
            assert_eq!(logins.load(Ordering::SeqCst), 0, "credentials sent to an unconfirmed host key");
        }
        // changed host key is refused before any login
        {
            let logins = Arc::new(AtomicUsize::new(0));
            let (port, fp) = serve(logins.clone());
            let pin = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
            let e = upload(&server(port, pin), Auth::Password("secret".into()), &[], &mut |_, _| true).unwrap_err();
            assert!(e.contains("changed") && e.contains(&fp) && e.contains(pin), "{e}");
            assert_eq!(logins.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn check_fails_as_the_upload_would() {
        let auth = || Auth::Password("secret".into());
        assert!(check(&Server::default(), auth()).unwrap_err().contains("host"));
        let logins = Arc::new(AtomicUsize::new(0));
        let (port, fp) = serve(logins.clone());
        let e = check(&server(port, ""), auth()).unwrap_err();
        assert!(e.contains(&fp) && e.contains("not trusted"), "{e}");
        let e = check(&server(port, "SHA256:AAAA"), auth()).unwrap_err();
        assert!(e.contains("changed") && e.contains(&fp), "{e}");
        assert_eq!(logins.load(Ordering::SeqCst), 0, "credentials sent to an unconfirmed host key");
        let e = check(&server(port, &fp), auth()).unwrap_err();
        assert!(e.contains("rejected the login") || e.contains("login failed"), "{e}");
        assert_eq!(logins.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn host_key_shows_the_fingerprint_without_logging_in_and_a_confirmed_pin_logs_in() {
        let logins = Arc::new(AtomicUsize::new(0));
        let (port, fp) = serve(logins.clone());
        assert_eq!(host_key(&server(port, "")).unwrap(), fp);
        assert_eq!(logins.load(Ordering::SeqCst), 0);
        // pinned: the login goes ahead (and this server rejects it)
        let e = upload(&server(port, &fp), Auth::Password("secret".into()), &[], &mut |_, _| true).unwrap_err();
        assert!(e.contains("rejected the login") || e.contains("login failed"), "{e}");
        assert_eq!(logins.load(Ordering::SeqCst), 1);
    }

    use crate::sftp_testserver::{self, PASSWORD, USER};

    fn test_server(port: u16) -> Server {
        Server { host: "127.0.0.1".into(), port, user: USER.into(), ..Server::default() }
    }

    #[test]
    fn a_session_lists_stats_makes_renames_and_removes() {
        let srv = sftp_testserver::start(3).unwrap();
        let s = Session::connect_pinned(&test_server(srv.port), Auth::Password(PASSWORD.into()), &["SHA256:other".into(), srv.fingerprint.clone()])
            .unwrap();
        assert_eq!(s.fingerprint(), srv.fingerprint);
        assert!(!s.is_closed());
        assert_eq!(s.stat("/nothing").unwrap(), None);
        s.mkdir("/a").unwrap();
        assert!(s.mkdir("/a").is_err(), "already there");
        assert!(s.mkdir("/x/y").is_err(), "no parent");
        s.write("/a/one.txt", b"hello").unwrap();
        s.mkdir("/a/sub").unwrap();
        assert_eq!(s.stat("/a/one.txt").unwrap(), Some(Stat { dir: false, size: 5, mtime: Some(1_700_000_000) }));
        assert!(s.stat("/a").unwrap().unwrap().dir);
        let names: Vec<(String, bool)> = s.list("/a", 100).unwrap().into_iter().map(|e| (e.name, e.stat.dir)).collect();
        assert_eq!(names, vec![("one.txt".to_string(), false), ("sub".to_string(), true)]);
        assert_eq!(s.list("/a", 1).unwrap().len(), 1, "capped");
        assert!(s.list("/nothing", 10).is_err());
        s.rename("/a/one.txt", "/a/sub/two.txt").unwrap();
        assert!(srv.with_fs(|fs| fs.files.contains_key("/a/sub/two.txt")));
        assert!(s.remove_dir("/a/sub").is_err(), "not empty");
        s.remove_file("/a/sub/two.txt").unwrap();
        s.remove_dir("/a/sub").unwrap();
        assert!(s.remove_file("/a/sub/two.txt").is_err());
        s.close();
    }

    #[test]
    fn uploads_and_downloads_stream_through_a_temporary_name() {
        let srv = sftp_testserver::start(4).unwrap();
        let s = Session::connect_pinned(&test_server(srv.port), Auth::Password(PASSWORD.into()), std::slice::from_ref(&srv.fingerprint)).unwrap();
        let data: Vec<u8> = (0..CHUNK * 2 + 77).map(|i| (i % 251) as u8).collect();
        let mut seen = Vec::new();
        let n = s
            .upload(&mut data.as_slice(), "/big.bin", false, &mut |b| {
                seen.push(b);
                true
            })
            .unwrap();
        assert_eq!(n, data.len() as u64);
        assert!(seen.len() >= 3 && seen.last() == Some(&n), "{seen:?}");
        assert_eq!(srv.with_fs(|fs| fs.files.get("/big.bin").cloned()), Some(data.clone()));
        assert_eq!(srv.with_fs(|fs| fs.files.len()), 1, "no temporary file left");
        // something there: refused unless overwrite
        let e = s.upload(&mut &b"new"[..], "/big.bin", false, &mut |_| true).unwrap_err();
        assert!(e.contains("already"), "{e}");
        s.upload(&mut &b"new"[..], "/big.bin", true, &mut |_| true).unwrap();
        assert_eq!(srv.with_fs(|fs| fs.files.get("/big.bin").cloned()), Some(b"new".to_vec()));
        // cancelled: nothing at the name, no temporary file
        let e = s.upload(&mut data.as_slice(), "/c.bin", false, &mut |b| b == 0).unwrap_err();
        assert_eq!(e, "cancelled");
        assert_eq!(srv.with_fs(|fs| fs.files.keys().cloned().collect::<Vec<_>>()), vec!["/big.bin".to_string()]);
        // a missing folder, a path that names no file
        assert!(s.upload(&mut &b"x"[..], "/no/where.bin", false, &mut |_| true).is_err());
        assert!(s.upload(&mut &b"x"[..], "/dir/", false, &mut |_| true).is_err());
        // download
        s.upload(&mut data.as_slice(), "/big.bin", true, &mut |_| true).unwrap();
        let mut out = Vec::new();
        assert_eq!(s.download("/big.bin", &mut out, &mut |_| true).unwrap(), data.len() as u64);
        assert_eq!(out, data);
        assert_eq!(s.download("/big.bin", &mut Vec::new(), &mut |b| b == 0).unwrap_err(), "cancelled");
        assert!(s.download("/nothing", &mut Vec::new(), &mut |_| true).is_err());
        assert!(s.download("/", &mut Vec::new(), &mut |_| true).unwrap_err().contains("folder"));
    }

    /// Replacing a file never leaves neither: with `posix-rename` in one step; without it the old
    /// file is moved aside and put back when the new one can't take its place. A refused upload is
    /// kept at its temporary name, which the error gives.
    #[test]
    fn replacing_a_file_never_loses_either_copy() {
        for posix in [false, true] {
            let srv = sftp_testserver::start(if posix { 7 } else { 8 }).unwrap();
            srv.with_fs(|fs| fs.posix_rename = posix);
            let s = Session::connect_pinned(&test_server(srv.port), Auth::Password(PASSWORD.into()), std::slice::from_ref(&srv.fingerprint)).unwrap();
            s.write("/a.txt", b"old").unwrap();
            s.write("/b.txt", b"new").unwrap();
            s.replace("/b.txt", "/a.txt").unwrap();
            assert_eq!(
                srv.with_fs(|fs| fs.files.clone().into_iter().collect::<Vec<_>>()),
                vec![("/a.txt".to_string(), b"new".to_vec())],
                "posix {posix}"
            );
            s.upload(&mut &b"newer"[..], "/a.txt", true, &mut |_| true).unwrap();
            assert_eq!(srv.with_fs(|fs| fs.files.clone().into_iter().collect::<Vec<_>>()), vec![("/a.txt".to_string(), b"newer".to_vec())]);
            // a folder is never replaced
            s.mkdir("/d").unwrap();
            s.write("/c.txt", b"c").unwrap();
            assert!(s.replace("/c.txt", "/d").is_err());
            assert!(srv.with_fs(|fs| fs.dirs.contains("/d") && fs.files.contains_key("/c.txt")));
            s.remove_file("/c.txt").unwrap();
            // the server refuses to put the upload in place: the old file stays, the upload is kept
            srv.with_fs(|fs| fs.refuse_renames_from = Some(".part-".into()));
            let e = s.upload(&mut &b"lost?"[..], "/a.txt", true, &mut |_| true).unwrap_err();
            let files = srv.with_fs(|fs| fs.files.clone());
            assert_eq!(files.get("/a.txt").map(Vec::as_slice), Some(&b"newer"[..]), "posix {posix}: {e}");
            let part = files.iter().find(|(k, _)| k.starts_with("/.a.txt.part-")).map(|(k, v)| (k.clone(), v.clone())).unwrap();
            assert_eq!(part.1, b"lost?");
            assert!(e.contains(&part.0) && e.contains("kept"), "{e}");
            assert_eq!(files.len(), 2, "nothing else left behind: {files:?}");
        }
    }

    /// A listing stops at `max` entries and at a server that never says it is done.
    #[test]
    fn a_listing_is_capped_and_ends() {
        let srv = sftp_testserver::start(9).unwrap();
        let s = Session::connect_pinned(&test_server(srv.port), Auth::Password(PASSWORD.into()), std::slice::from_ref(&srv.fingerprint)).unwrap();
        for i in 0..5 {
            s.write(&format!("/f{i}"), b"x").unwrap();
        }
        assert_eq!(s.list("/", 3).unwrap().len(), 3);
        srv.with_fs(|fs| fs.endless_listing = true);
        let all = s.list("/", 12).unwrap();
        assert_eq!(all.len(), 12, "batches read until the cap");
        assert!(all.windows(2).all(|w| w[0].name <= w[1].name), "sorted");
        assert_eq!(s.list("/", 0).unwrap(), Vec::new());
    }

    #[test]
    fn a_key_logs_in_and_a_wrong_password_or_key_does_not() {
        let srv = sftp_testserver::start(5).unwrap();
        let pins = std::slice::from_ref(&srv.fingerprint);
        let s = Session::connect_pinned(&test_server(srv.port), Auth::Key { pem: srv.client_key.clone(), passphrase: None }, pins).unwrap();
        assert_eq!(s.stat("/").unwrap().map(|s| s.dir), Some(true));
        let e = Session::connect_pinned(&test_server(srv.port), Auth::Password("wrong".into()), pins).err().unwrap();
        assert!(e.to_string().contains("rejected the login"), "{e}");
        let other = sftp_testserver::start(6).unwrap();
        let e = Session::connect_pinned(&test_server(srv.port), Auth::Key { pem: other.client_key.clone(), passphrase: None }, pins).err().unwrap();
        assert!(e.to_string().contains("rejected the login"), "{e}");
        let e = Session::connect_pinned(&test_server(srv.port), Auth::Key { pem: "not a key".into(), passphrase: None }, pins).err().unwrap();
        assert!(e.to_string().contains("private key"), "{e}");
        // unpinned, changed: no login sent, the key named
        let before = srv.logins.load(Ordering::SeqCst);
        let e = Session::connect_pinned(&test_server(srv.port), Auth::Password(PASSWORD.into()), &[]).err().unwrap();
        assert_eq!(e, ConnectError::Untrusted { host: "127.0.0.1".into(), fingerprint: srv.fingerprint.clone() });
        let e = Session::connect_pinned(&test_server(srv.port), Auth::Password(PASSWORD.into()), &["SHA256:x".into()]).err().unwrap();
        assert_eq!(e.fingerprint(), Some(srv.fingerprint.as_str()));
        assert!(matches!(e, ConnectError::Changed { .. }));
        assert_eq!(srv.logins.load(Ordering::SeqCst), before);
    }

    #[test]
    fn remote_names_split_into_folder_and_file() {
        assert_eq!(split_remote("/a/b.txt"), Some(("/a/", "b.txt")));
        assert_eq!(split_remote("b.txt"), Some(("", "b.txt")));
        for bad in ["", "/", "/a/", "/a/..", ".", "x/."] {
            assert_eq!(split_remote(bad), None, "{bad:?}");
        }
    }
}
