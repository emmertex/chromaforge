//! An SFTP server on localhost over an in-memory file system, for tests (this crate's, the
//! engine's and the plug-in host's): russh + russh-sftp, one fixed Ed25519 host key, one user who
//! logs in with a password or a private key. Every request is answered (a path that isn't there:
//! "no such file"); nothing it is sent can make it panic.
//!
//! Sources: own work, on the russh-sftp server API (Apache-2.0).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use russh::keys::HashAlg;
use russh::server::{Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version};

/// The user the server knows.
pub const USER: &str = "tester";
/// Its password.
pub const PASSWORD: &str = "test-sftp-password";

/// What the server holds: files by absolute path (`/a/b.txt`) and folders (`/a`; `/` is always
/// there).
#[derive(Default, Debug)]
pub struct MemFs {
    pub files: BTreeMap<String, Vec<u8>>,
    pub dirs: BTreeSet<String>,
    /// Offer `posix-rename@openssh.com` (a rename that replaces a file) to sessions started now.
    pub posix_rename: bool,
    /// Answer every READDIR with the folder's entries again, never "end".
    pub endless_listing: bool,
    /// Refuse every rename (plain or posix) whose old name contains this.
    pub refuse_renames_from: Option<String>,
}

/// A running server (it runs until the test process ends).
pub struct TestServer {
    pub port: u16,
    /// Its host key's fingerprint, `SHA256:…`.
    pub fingerprint: String,
    pub fs: Arc<Mutex<MemFs>>,
    /// How many logins it was sent (accepted or not).
    pub logins: Arc<AtomicUsize>,
    /// The private key (OpenSSH text) it accepts for [`USER`], besides the password.
    pub client_key: String,
}

impl TestServer {
    /// The files and folders now.
    pub fn with_fs<T>(&self, f: impl FnOnce(&mut MemFs) -> T) -> T {
        f(&mut self.fs.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

fn host_key(seed: u8) -> russh::keys::PrivateKey {
    russh::keys::PrivateKey::from(russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[seed; 32]))
}

/// Starts a server on a free port of 127.0.0.1, its host key made from `seed`.
pub fn start(seed: u8) -> Result<TestServer, String> {
    let key = host_key(seed);
    let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
    let client = host_key(seed.wrapping_add(101));
    let client_key = client.to_openssh(russh::keys::ssh_key::LineEnding::LF).map_err(|e| e.to_string())?.to_string();
    let client_public = client.public_key().clone();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let fs: Arc<Mutex<MemFs>> = Arc::default();
    let logins: Arc<AtomicUsize> = Arc::default();
    let (fs2, logins2) = (fs.clone(), logins.clone());
    std::thread::Builder::new()
        .name("sftp-test-server".into())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            rt.block_on(async move {
                let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
                let config = Arc::new(russh::server::Config {
                    keys: vec![key],
                    auth_rejection_time: Duration::from_millis(1),
                    auth_rejection_time_initial: Some(Duration::ZERO),
                    ..Default::default()
                });
                loop {
                    let Ok((sock, _)) = listener.accept().await else { return };
                    let ssh = Ssh { fs: fs2.clone(), logins: logins2.clone(), client: client_public.clone(), channels: HashMap::new() };
                    let config = config.clone();
                    tokio::spawn(async move {
                        if let Ok(s) = russh::server::run_stream(config, sock, ssh).await {
                            let _ = s.await;
                        }
                    });
                }
            });
        })
        .map_err(|e| e.to_string())?;
    Ok(TestServer { port, fingerprint, fs, logins, client_key })
}

struct Ssh {
    fs: Arc<Mutex<MemFs>>,
    logins: Arc<AtomicUsize>,
    client: russh::keys::PublicKey,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl russh::server::Handler for Ssh {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        self.logins.fetch_add(1, Ordering::SeqCst);
        Ok(if user == USER && password == PASSWORD { Auth::Accept } else { Auth::reject() })
    }

    async fn auth_publickey(&mut self, user: &str, key: russh::server::VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        self.logins.fetch_add(1, Ordering::SeqCst);
        Ok(if user == USER && key.public_key.key_data() == self.client.key_data() { Auth::Accept } else { Auth::reject() })
    }

    async fn channel_open_session(&mut self, channel: Channel<Msg>, reply: ChannelOpenHandle, _: &mut Session) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn channel_eof(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        session.close(channel)?;
        Ok(())
    }

    async fn subsystem_request(&mut self, id: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
        match (name, self.channels.remove(&id)) {
            ("sftp", Some(ch)) => {
                session.channel_success(id)?;
                russh_sftp::server::run(ch.into_stream(), Sftp { fs: self.fs.clone(), handles: HashMap::new(), next: 0 }).await;
            }
            _ => session.channel_failure(id)?,
        }
        Ok(())
    }
}

/// An open handle: a file (its path) or a folder listing (what is left to send).
enum Open {
    File(String),
    Dir(Option<Vec<File>>),
}

struct Sftp {
    fs: Arc<Mutex<MemFs>>,
    handles: HashMap<String, Open>,
    next: u32,
}

fn ok(id: u32) -> Status {
    Status { id, status_code: StatusCode::Ok, error_message: "Ok".into(), language_tag: "en-US".into() }
}

/// `path` made absolute (relative paths start at `/`), without `.` parts and trailing slashes.
fn norm(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    format!("/{}", parts.join("/"))
}

fn parent(path: &str) -> String {
    match path.rsplit_once('/') {
        Some(("", _)) | None => "/".into(),
        Some((d, _)) => d.into(),
    }
}

fn dir_attrs() -> FileAttributes {
    FileAttributes { permissions: Some(0o40755), size: Some(0), mtime: Some(1_700_000_000), ..FileAttributes::empty() }
}

fn file_attrs(len: usize) -> FileAttributes {
    FileAttributes { permissions: Some(0o100644), size: Some(len as u64), mtime: Some(1_700_000_000), ..FileAttributes::empty() }
}

impl MemFs {
    fn is_dir(&self, p: &str) -> bool {
        p == "/" || self.dirs.contains(p)
    }

    fn attrs(&self, p: &str) -> Option<FileAttributes> {
        if self.is_dir(p) {
            return Some(dir_attrs());
        }
        self.files.get(p).map(|f| file_attrs(f.len()))
    }

    fn children(&self, dir: &str) -> Vec<File> {
        let under = |p: &str| p != dir && parent(p) == dir;
        let name = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
        let mut out: Vec<File> = self.dirs.iter().filter(|p| under(p)).map(|p| File::new(name(p), dir_attrs())).collect();
        out.extend(self.files.iter().filter(|(p, _)| under(p)).map(|(p, f)| File::new(name(p), file_attrs(f.len()))));
        out
    }
}

impl Sftp {
    fn fs(&self) -> std::sync::MutexGuard<'_, MemFs> {
        self.fs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn file_of(&self, handle: &str) -> Result<String, StatusCode> {
        match self.handles.get(handle) {
            Some(Open::File(p)) => Ok(p.clone()),
            _ => Err(StatusCode::Failure),
        }
    }

    fn handle(&mut self, id: u32, open: Open) -> Handle {
        self.next = self.next.wrapping_add(1);
        let handle = format!("h{}", self.next);
        self.handles.insert(handle.clone(), open);
        Handle { id, handle }
    }
}

impl russh_sftp::server::Handler for Sftp {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _: u32, _: HashMap<String, String>) -> Result<Version, Self::Error> {
        let mut v = Version::new();
        if self.fs().posix_rename {
            v.extensions.insert("posix-rename@openssh.com".into(), "1".into());
        }
        Ok(v)
    }

    async fn extended(&mut self, id: u32, request: String, data: Vec<u8>) -> Result<russh_sftp::protocol::Packet, Self::Error> {
        if request != "posix-rename@openssh.com" || !self.fs().posix_rename {
            return Err(StatusCode::OpUnsupported);
        }
        // two strings, as hardlink@openssh.com's
        let (old, rest) = ssh_string(&data).ok_or(StatusCode::BadMessage)?;
        let (new, _) = ssh_string(rest).ok_or(StatusCode::BadMessage)?;
        let (from, to) = (norm(&old), norm(&new));
        let mut fs = self.fs();
        if fs.refuse_renames_from.as_ref().is_some_and(|x| from.contains(x.as_str())) || fs.is_dir(&to) || !fs.is_dir(&parent(&to)) {
            return Err(StatusCode::Failure);
        }
        let data = fs.files.remove(&from).ok_or(StatusCode::NoSuchFile)?;
        fs.files.insert(to, data);
        Ok(russh_sftp::protocol::Packet::Status(ok(id)))
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        Ok(Name { id, files: vec![File::dummy(norm(&path))] })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.fs().attrs(&norm(&path)).map(|attrs| Attrs { id, attrs }).ok_or(StatusCode::NoSuchFile)
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.fs().attrs(&norm(&path)).map(|attrs| Attrs { id, attrs }).ok_or(StatusCode::NoSuchFile)
    }

    async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, Self::Error> {
        let path = self.file_of(&handle)?;
        self.fs().attrs(&path).map(|attrs| Attrs { id, attrs }).ok_or(StatusCode::NoSuchFile)
    }

    async fn mkdir(&mut self, id: u32, path: String, _: FileAttributes) -> Result<Status, Self::Error> {
        let path = norm(&path);
        let mut fs = self.fs();
        if fs.attrs(&path).is_some() {
            return Err(StatusCode::Failure);
        }
        if !fs.is_dir(&parent(&path)) {
            return Err(StatusCode::NoSuchFile);
        }
        fs.dirs.insert(path);
        Ok(ok(id))
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, Self::Error> {
        let path = norm(&path);
        let mut fs = self.fs();
        if !fs.dirs.contains(&path) {
            return Err(StatusCode::NoSuchFile);
        }
        if !fs.children(&path).is_empty() {
            return Err(StatusCode::Failure);
        }
        fs.dirs.remove(&path);
        Ok(ok(id))
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let path = norm(&path);
        let files = {
            let fs = self.fs();
            if !fs.is_dir(&path) {
                return Err(StatusCode::NoSuchFile);
            }
            fs.children(&path)
        };
        Ok(self.handle(id, Open::Dir(Some(files))))
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        match self.handles.get_mut(&handle) {
            Some(Open::Dir(files)) if self.fs.lock().unwrap_or_else(PoisonError::into_inner).endless_listing => {
                Ok(Name { id, files: files.clone().unwrap_or_default() })
            }
            Some(Open::Dir(files)) => match files.take() {
                Some(files) => Ok(Name { id, files }),
                None => Err(StatusCode::Eof),
            },
            _ => Err(StatusCode::Failure),
        }
    }

    async fn open(&mut self, id: u32, filename: String, flags: OpenFlags, _: FileAttributes) -> Result<Handle, Self::Error> {
        let path = norm(&filename);
        {
            let mut fs = self.fs();
            if !fs.is_dir(&parent(&path)) || fs.is_dir(&path) {
                return Err(StatusCode::NoSuchFile);
            }
            let there = fs.files.contains_key(&path);
            if flags.contains(OpenFlags::CREATE) {
                if there && flags.contains(OpenFlags::EXCLUDE) {
                    return Err(StatusCode::Failure);
                }
                let f = fs.files.entry(path.clone()).or_default();
                if flags.contains(OpenFlags::TRUNCATE) {
                    f.clear();
                }
            } else if !there {
                return Err(StatusCode::NoSuchFile);
            }
        }
        Ok(self.handle(id, Open::File(path)))
    }

    async fn read(&mut self, id: u32, handle: String, offset: u64, len: u32) -> Result<Data, Self::Error> {
        let path = self.file_of(&handle)?;
        let fs = self.fs();
        let f = fs.files.get(&path).ok_or(StatusCode::NoSuchFile)?;
        let start = usize::try_from(offset).map_err(|_| StatusCode::Eof)?;
        if start >= f.len() {
            return Err(StatusCode::Eof);
        }
        let end = start.saturating_add(len as usize).min(f.len());
        Ok(Data { id, data: f.get(start..end).unwrap_or_default().to_vec() })
    }

    async fn write(&mut self, id: u32, handle: String, offset: u64, data: Vec<u8>) -> Result<Status, Self::Error> {
        let path = self.file_of(&handle)?;
        let mut fs = self.fs();
        let f = fs.files.get_mut(&path).ok_or(StatusCode::NoSuchFile)?;
        let start = usize::try_from(offset).map_err(|_| StatusCode::Failure)?;
        let end = start.checked_add(data.len()).filter(|e| *e <= 1 << 30).ok_or(StatusCode::Failure)?;
        if f.len() < end {
            f.resize(end, 0);
        }
        f.get_mut(start..end).ok_or(StatusCode::Failure)?.copy_from_slice(&data);
        Ok(ok(id))
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        self.handles.remove(&handle);
        Ok(ok(id))
    }

    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
        match self.fs().files.remove(&norm(&filename)) {
            Some(_) => Ok(ok(id)),
            None => Err(StatusCode::NoSuchFile),
        }
    }

    async fn rename(&mut self, id: u32, oldpath: String, newpath: String) -> Result<Status, Self::Error> {
        let (from, to) = (norm(&oldpath), norm(&newpath));
        let mut fs = self.fs();
        if fs.refuse_renames_from.as_ref().is_some_and(|x| from.contains(x.as_str())) {
            return Err(StatusCode::PermissionDenied);
        }
        // as OpenSSH: nothing may be at the new name, and its folder must be there
        if fs.attrs(&to).is_some() || !fs.is_dir(&parent(&to)) {
            return Err(StatusCode::Failure);
        }
        if let Some(data) = fs.files.remove(&from) {
            fs.files.insert(to, data);
            return Ok(ok(id));
        }
        if !fs.dirs.contains(&from) || to.starts_with(&format!("{from}/")) {
            return Err(StatusCode::NoSuchFile);
        }
        let prefix = format!("{from}/");
        let moved = |p: &String| p.strip_prefix(&prefix).map(|rest| format!("{to}/{rest}"));
        let dirs: Vec<String> = fs.dirs.iter().filter(|p| p.starts_with(&prefix) || **p == from).cloned().collect();
        for d in dirs {
            fs.dirs.remove(&d);
            fs.dirs.insert(if d == from { to.clone() } else { moved(&d).unwrap_or(d) });
        }
        let files: Vec<String> = fs.files.keys().filter(|p| p.starts_with(&prefix)).cloned().collect();
        for f in files {
            if let (Some(data), Some(new)) = (fs.files.remove(&f), moved(&f)) {
                fs.files.insert(new, data);
            }
        }
        Ok(ok(id))
    }
}

/// An SSH string (a 32-bit big-endian length, then the bytes) at the start of `b`, and what follows.
fn ssh_string(b: &[u8]) -> Option<(String, &[u8])> {
    let len = u32::from_be_bytes(b.get(..4)?.try_into().ok()?) as usize;
    let end = len.checked_add(4)?;
    Some((String::from_utf8(b.get(4..end)?.to_vec()).ok()?, b.get(end..)?))
}
