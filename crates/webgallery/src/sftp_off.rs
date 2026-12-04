//! The SFTP API in a build without the `sftp` feature: every connection is refused with a reason.

use std::io::{Read, Write};

pub use crate::settings::Server;

/// Why every call fails here.
pub const OFF: &str = "SFTP is not part of this build";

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
    pub fingerprint: String,
}

/// Why [`Session::connect`] got no session (here: always [`ConnectError::Failed`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectError {
    Untrusted { host: String, fingerprint: String },
    Changed { host: String, expected: Vec<String>, fingerprint: String },
    Failed(String),
}

impl ConnectError {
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
            ConnectError::Failed(e) => f.write_str(e),
            _ => f.write_str(OFF),
        }
    }
}

impl From<ConnectError> for String {
    fn from(e: ConnectError) -> String {
        e.to_string()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stat {
    pub dir: bool,
    pub size: u64,
    pub mtime: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub stat: Stat,
}

/// No connection can be made in this build, so none exists.
pub struct Session {
    never: std::convert::Infallible,
}

impl Session {
    pub fn connect(_server: &Server, _auth: Auth) -> Result<Session, ConnectError> {
        Err(ConnectError::Failed(OFF.into()))
    }
    pub fn connect_pinned(_server: &Server, _auth: Auth, _pins: &[String]) -> Result<Session, ConnectError> {
        Err(ConnectError::Failed(OFF.into()))
    }
    pub fn fingerprint(&self) -> &str {
        match self.never {}
    }
    pub fn is_closed(&self) -> bool {
        match self.never {}
    }
    pub fn stat(&self, _path: &str) -> Result<Option<Stat>, String> {
        match self.never {}
    }
    pub fn list(&self, _path: &str, _max: usize) -> Result<Vec<Entry>, String> {
        match self.never {}
    }
    pub fn mkdir(&self, _path: &str) -> Result<(), String> {
        match self.never {}
    }
    pub fn rename(&self, _from: &str, _to: &str) -> Result<(), String> {
        match self.never {}
    }
    pub fn replace(&self, _from: &str, _to: &str) -> Result<(), String> {
        match self.never {}
    }
    pub fn remove_file(&self, _path: &str) -> Result<(), String> {
        match self.never {}
    }
    pub fn remove_dir(&self, _path: &str) -> Result<(), String> {
        match self.never {}
    }
    pub fn write(&self, _path: &str, _data: &[u8]) -> Result<(), String> {
        match self.never {}
    }
    pub fn upload(&self, _from: &mut dyn Read, _to: &str, _overwrite: bool, _progress: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        match self.never {}
    }
    pub fn download(&self, _from: &str, _to: &mut dyn Write, _progress: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        match self.never {}
    }
    pub fn close(self) {}
}

pub fn host_key(_server: &Server) -> Result<String, String> {
    Err(OFF.into())
}

pub fn upload(
    _server: &Server,
    _auth: Auth,
    _files: &[(String, Vec<u8>)],
    _progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<Uploaded, String> {
    Err(OFF.into())
}

pub fn check(_server: &Server, _auth: Auth) -> Result<(), String> {
    Err(OFF.into())
}

pub fn remove(_server: &Server, _auth: Auth, _rels: &[String]) -> Result<String, String> {
    Err(OFF.into())
}
