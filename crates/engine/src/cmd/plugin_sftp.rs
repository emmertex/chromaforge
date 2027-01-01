//! The plug-ins' `sftp.*` host calls ([`lcc_plugins::sftp`]) on the app's SFTP client
//! ([`lcc_webgallery::sftp::Session`]): a connection logged in on the caller's thread (a worker for
//! hooks and jobs; the session isn't needed), held by the plug-in call until it ends, and the
//! upload servers the user saved with `web.saveServer` (their login read from the keychain or key
//! file on the session's thread, never shown to the plug-in).
//!
//! Built without the `sftp` feature, [`lcc_webgallery::sftp`] refuses every connection, so every
//! call reports that SFTP is not part of this build.

use std::io::{Read, Write};

use lcc_plugins::sftp::{SavedServer, SftpConn, SftpEntry, SftpLogin, SftpOpenError, SftpStat, SftpTarget};
use lcc_webgallery::sftp::{self, Auth, ConnectError, Server};
use serde_json::json;

use crate::Session;

/// The host key fingerprint of `host`:`port`, without logging in (`sftp.hostKey`).
pub(super) fn host_key(host: &str, port: u16) -> Result<String, String> {
    sftp::host_key(&Server { host: host.to_string(), port, ..Server::default() })
}

/// Logs in to `target` when its host key is one of `target.pins` (`sftp.*`).
pub(super) fn open(target: &SftpTarget) -> Result<Box<dyn SftpConn>, SftpOpenError> {
    let server = Server { host: target.host.clone(), port: target.port, user: target.user.clone(), ..Server::default() };
    let auth = match &target.login {
        SftpLogin::Password(p) => Auth::Password(p.clone()),
        SftpLogin::Key { pem, passphrase } => Auth::Key { pem: pem.clone(), passphrase: passphrase.clone() },
    };
    match sftp::Session::connect_pinned(&server, auth, &target.pins) {
        Ok(s) => Ok(Box::new(Conn(s))),
        Err(ConnectError::Untrusted { fingerprint, .. } | ConnectError::Changed { fingerprint, .. }) => Err(SftpOpenError::HostKey { fingerprint }),
        Err(ConnectError::Failed(e)) => Err(SftpOpenError::Failed(e)),
    }
}

/// The upload server saved as `name` (`web.saveServer`), and with `login` its login: the saved
/// password or key passphrase from the keychain, the key file read now (without, neither is
/// touched).
pub(super) fn saved(s: &mut Session, name: &str, login: bool) -> Result<SavedServer, String> {
    const C: &str = "sftp";
    let server = super::web::server_param(s, &json!({"server": name}), C).map_err(|e| e.to_string())?;
    let login = if login {
        Some(match super::web::server_auth(s, &server, None, C).map_err(|e| e.to_string())? {
            Auth::Password(p) => SftpLogin::Password(p),
            Auth::Key { pem, passphrase } => SftpLogin::Key { pem, passphrase },
        })
    } else {
        None
    };
    Ok(SavedServer {
        host: server.host.trim().to_string(),
        port: if server.port == 0 { 22 } else { server.port },
        user: server.user.trim().to_string(),
        path: server.path.trim().to_string(),
        pin: server.known_fingerprint.trim().to_string(),
        login,
    })
}

/// A plug-in call's connection.
struct Conn(sftp::Session);

fn stat_of(s: sftp::Stat) -> SftpStat {
    SftpStat { dir: s.dir, size: s.size, mtime: s.mtime }
}

impl SftpConn for Conn {
    fn is_closed(&self) -> bool {
        self.0.is_closed()
    }
    fn stat(&mut self, path: &str) -> Result<Option<SftpStat>, String> {
        Ok(self.0.stat(path)?.map(stat_of))
    }
    fn list(&mut self, path: &str, max: usize) -> Result<Vec<SftpEntry>, String> {
        Ok(self.0.list(path, max)?.into_iter().map(|e| SftpEntry { name: e.name, stat: stat_of(e.stat) }).collect())
    }
    fn mkdir(&mut self, path: &str) -> Result<(), String> {
        self.0.mkdir(path)
    }
    fn rename(&mut self, from: &str, to: &str, replace: bool) -> Result<(), String> {
        if replace { self.0.replace(from, to) } else { self.0.rename(from, to) }
    }
    fn remove(&mut self, path: &str, dir: bool) -> Result<(), String> {
        if dir { self.0.remove_dir(path) } else { self.0.remove_file(path) }
    }
    fn upload(&mut self, from: &mut dyn Read, to: &str, overwrite: bool, tick: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        self.0.upload(from, to, overwrite, tick)
    }
    fn download(&mut self, from: &str, to: &mut dyn Write, tick: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        self.0.download(from, to, tick)
    }
}

#[cfg(all(test, feature = "sftp"))]
mod tests {
    use super::*;
    use lcc_webgallery::sftp_testserver::{self, PASSWORD, USER};

    fn target(port: u16, pins: Vec<String>) -> SftpTarget {
        SftpTarget { host: "127.0.0.1".into(), port, user: USER.into(), login: SftpLogin::Password(PASSWORD.into()), pins }
    }

    /// A real connection to an in-process SFTP server: refused (naming the key) until its key is
    /// pinned, then files go up and come back.
    #[test]
    fn a_plugin_connection_is_pinned_and_streams_files() {
        let srv = sftp_testserver::start(21).unwrap();
        let e = open(&target(srv.port, vec![])).err().unwrap();
        assert_eq!(e, SftpOpenError::HostKey { fingerprint: srv.fingerprint.clone() });
        assert_eq!(host_key("127.0.0.1", srv.port).unwrap(), srv.fingerprint);
        let mut c = open(&target(srv.port, vec![srv.fingerprint.clone()])).unwrap();
        c.mkdir("/in").unwrap();
        assert_eq!(c.upload(&mut &b"hello"[..], "/in/a.txt", false, &mut |_| true).unwrap(), 5);
        assert_eq!(c.list("/in", 10).unwrap().iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), vec!["a.txt"]);
        let mut back = Vec::new();
        assert_eq!(c.download("/in/a.txt", &mut back, &mut |_| true).unwrap(), 5);
        assert_eq!(back, b"hello");
        c.remove("/in/a.txt", false).unwrap();
        c.remove("/in", true).unwrap();
        assert_eq!(c.stat("/in").unwrap(), None);
        assert!(!c.is_closed());
        let bad = SftpTarget { login: SftpLogin::Password("wrong".into()), ..target(srv.port, vec![srv.fingerprint.clone()]) };
        assert!(matches!(open(&bad), Err(SftpOpenError::Failed(e)) if e.contains("rejected")));
    }

    // test code, though the lint doesn't see it in an included file's helper
    #[allow(clippy::unwrap_used)]
    mod contract {
        include!("../../../plugins/tests/sftp_contract/mod.rs");
    }

    /// The real connection keeps the same contract as the fake the host calls are tested against.
    #[test]
    fn the_real_connection_keeps_the_contract_of_the_trait() {
        let srv = sftp_testserver::start(23).unwrap();
        let mut c = open(&target(srv.port, vec![srv.fingerprint.clone()])).unwrap();
        c.mkdir("/work").unwrap();
        contract::conn_contract(c.as_mut(), "/work");
    }

    /// A server the user saved (`web.saveServer` + `web.trustServer`): the host gets its login
    /// (from the keychain) and its pinned key, and logs in with them.
    #[test]
    fn a_saved_server_brings_its_login_and_pin() {
        use lcc_plugins::HostApi;
        let srv = sftp_testserver::start(22).unwrap();
        let dir = lcc_testkit::TempDir::new("lcc-plugin-sftp-saved");
        let mut s = Session::with_demo();
        s.remote.connections_path = Some(dir.join("connections.json"));
        s.set_secret_store(std::sync::Arc::new(crate::remote::MemorySecrets::default()));
        let box_server = json!({"name": "Box", "host": "127.0.0.1", "port": srv.port, "user": USER, "path": "/up"});
        s.execute("web.saveServer", &json!({"server": box_server, "password": PASSWORD})).unwrap();
        s.execute("web.trustServer", &json!({"name": "box", "fingerprint": srv.fingerprint})).unwrap();
        let saved = crate::cmd::plugins::SessionHost(&mut s).sftp_server("BOX", true).unwrap();
        assert_eq!((saved.port, saved.path.as_str(), saved.pin.as_str()), (srv.port, "/up", srv.fingerprint.as_str()));
        assert_eq!(saved.login, Some(SftpLogin::Password(PASSWORD.into())));
        // looked up without its login: nothing read from the secret store
        let bare = crate::cmd::plugins::SessionHost(&mut s).sftp_server("box", false).unwrap();
        assert_eq!((bare.host.as_str(), bare.login), (saved.host.as_str(), None));
        let t = SftpTarget { host: saved.host, port: saved.port, user: saved.user, login: saved.login.unwrap(), pins: vec![saved.pin] };
        assert!(open(&t).is_ok());
        assert!(crate::cmd::plugins::SessionHost(&mut s).sftp_server("nope", false).is_err());
    }
}
