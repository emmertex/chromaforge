//! Device identity (random id, display name, Ed25519 key) and paired-device store (`<settings>/sync/peers.json`).
//! The private key is user-readable only on Unix and only authenticates transport, not data at rest.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Signer as _, SigningKey, Verifier as _, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// Max device name length in chars.
pub const MAX_NAME: usize = 64;

/// Why a typed address or port isn't usable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressProblem {
    /// There is no `host:port` shape (no port, or an IPv6 address without brackets).
    Shape,
    /// The host is empty or isn't a name or an IP address.
    Host,
    /// The port isn't a number from 1 to 65535.
    Port,
}

impl std::fmt::Display for AddressProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            AddressProblem::Shape => "the address must look like host:port",
            AddressProblem::Host => "the host must be a name or an IP address",
            AddressProblem::Port => "the port must be a number from 1 to 65535",
        })
    }
}

fn port_number(s: &str) -> Option<u16> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse::<u16>().ok()).flatten().filter(|p| *p != 0)
}

/// A `host:port` typed by hand, in the form that is stored: the host a name or an IP address (an IPv6 one in
/// brackets), the port 1 to 65535. Empty means no address (`None`).
pub fn parse_address(text: &str) -> std::result::Result<Option<String>, AddressProblem> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let (host, port) = if let Some(rest) = t.strip_prefix('[') {
        let (v6, after) = rest.split_once(']').ok_or(AddressProblem::Shape)?;
        let port = after.strip_prefix(':').ok_or(AddressProblem::Shape)?;
        v6.parse::<std::net::Ipv6Addr>().map_err(|_| AddressProblem::Host)?;
        (format!("[{v6}]"), port)
    } else {
        let (host, port) = t.rsplit_once(':').ok_or(AddressProblem::Shape)?;
        if host.contains(':') {
            return Err(AddressProblem::Shape);
        }
        let name = host.len() <= 253
            && !host.is_empty()
            && host.split('.').all(|l| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
            && !host.starts_with('-');
        if !name {
            return Err(AddressProblem::Host);
        }
        (host.to_string(), port)
    };
    let port = port_number(port).ok_or(AddressProblem::Port)?;
    Ok(Some(format!("{host}:{port}")))
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    /// 32 hex digits; immutable.
    pub device_id: String,
    pub name: String,
    /// Base64 Ed25519 secret key.
    secret: String,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity").field("device_id", &self.device_id).field("name", &self.name).finish_non_exhaustive()
    }
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| Error::Io(format!("no random source: {e}")))?;
    Ok(b)
}

pub fn random_id() -> Result<String> {
    Ok(hex(&random::<16>()?))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn clean_name(name: &str, fallback: &str) -> String {
    let s: String = name.chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    let s = s.trim();
    if s.is_empty() { fallback.to_string() } else { s.to_string() }
}

impl Identity {
    pub fn generate(name: &str) -> Result<Identity> {
        let id: [u8; 16] = random()?;
        let secret: [u8; 32] = random()?;
        Ok(Identity { device_id: hex(&id), name: clean_name(name, "Device"), secret: B64.encode(secret) })
    }

    fn signing_key(&self) -> Result<SigningKey> {
        let bytes = B64.decode(&self.secret).map_err(|_| Error::Corrupt("the device key".into()))?;
        let bytes: [u8; 32] = bytes.try_into().map_err(|_| Error::Corrupt("the device key".into()))?;
        Ok(SigningKey::from_bytes(&bytes))
    }

    /// Base64 Ed25519 public key.
    pub fn public_key(&self) -> Result<String> {
        Ok(B64.encode(self.signing_key()?.verifying_key().to_bytes()))
    }

    pub(crate) fn sign(&self, msg: &[u8]) -> Result<[u8; 64]> {
        Ok(self.signing_key()?.sign(msg).to_bytes())
    }
}

pub(crate) fn verify(key: &str, msg: &[u8], sig: &[u8]) -> bool {
    let Ok(bytes) = B64.decode(key) else { return false };
    let Ok(bytes) = <[u8; 32]>::try_from(bytes) else { return false };
    let Ok(vk) = VerifyingKey::from_bytes(&bytes) else { return false };
    let Ok(sig) = Signature::from_slice(sig) else { return false };
    vk.verify(msg, &sig).is_ok()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Peer {
    pub device_id: String,
    pub name: String,
    /// Base64 Ed25519 public key.
    pub public_key: String,
    /// Unix seconds.
    pub paired_at: u64,
    /// Where to reach it when mDNS can't (a VPN such as Tailscale): "host:port", the host a name or
    /// an IP. Optional; set by hand, or by a pairing with a typed address (on both sides).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Store {
    pub identity: Identity,
    #[serde(default)]
    pub peers: Vec<Peer>,
    /// The TCP port the listener was on last time, bound again at the next start (so a paired device can
    /// keep a manual [`Peer::address`] for this one). Picked and saved by the service on a first run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_port: Option<u16>,
}

const MAX_FILE: u64 = 1 << 20;
const MAX_PEERS: usize = 1024;

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(std::ffi::OsStr::to_os_string).unwrap_or_else(|| "peers.json".into());
    name.push(suffix);
    path.with_file_name(name)
}

/// Best-effort advisory lock on `<path>.lock` across concurrent app instances.
fn lock_store(path: &Path) -> Option<std::fs::File> {
    let f = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(sibling(path, ".lock")).ok()?;
    for _ in 0..40 {
        match f.try_lock() {
            Ok(()) => return Some(f),
            Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(std::fs::TryLockError::Error(_)) => return None,
        }
    }
    None
}

fn name_key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// Returns `base` or `"<base> <n>"` not in `taken` (case/whitespace-insensitive, <= [`MAX_NAME`] chars).
pub fn unique_name(base: &str, taken: &[String]) -> String {
    let base = clean_name(base, "Device");
    let taken: std::collections::HashSet<String> = taken.iter().map(|t| name_key(t)).collect();
    if !taken.contains(&name_key(&base)) {
        return base;
    }
    // `taken.len() + 1` different candidates: at least one of them is free
    for n in 2..=taken.len().saturating_add(2) {
        let suffix = format!(" {n}");
        let keep = MAX_NAME.saturating_sub(suffix.chars().count());
        let stem: String = base.chars().take(keep).collect();
        let candidate = format!("{}{suffix}", stem.trim_end());
        if !taken.contains(&name_key(&candidate)) {
            return candidate;
        }
    }
    base
}

impl Store {
    /// What the file at `path` holds; `Ok(None)` when there is no file. A file that can't be used
    /// is [`Error::Corrupt`]; one that can't be read is [`Error::Io`].
    fn read(path: &Path) -> Result<Option<Store>> {
        // (a FIFO or a device named for the file is not opened; a link is followed, as the app's folder may sit behind one)
        let bytes = match lcc_readcap::read(path, MAX_FILE) {
            Ok(b) => b,
            Err(lcc_readcap::ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(lcc_readcap::ReadError::TooLarge(_)) => return Err(Error::Corrupt(format!("{} is too large", path.display()))),
            Err(e) => return Err(Error::Io(format!("{}: {e}", path.display()))),
        };
        let store: Store = serde_json::from_slice(&bytes).map_err(|e| Error::Corrupt(format!("{}: {e}", path.display())))?;
        store.identity.signing_key()?;
        Ok(Some(store))
    }

    fn create(path: &Path, name: &str) -> Result<Store> {
        let store = Store { identity: Identity::generate(name)?, peers: Vec::new(), listen_port: None };
        store.save(path)?;
        Ok(store)
    }

    /// Loads or creates a new identity; returns [`Error::Corrupt`] on invalid file (see [`Store::load_or_recover`]).
    pub fn load_or_create(path: &Path, name: &str) -> Result<Store> {
        match Self::read(path)? {
            Some(store) => Ok(store),
            None => Self::create(path, name),
        }
    }

    /// Like [`Store::load_or_create`], but moves corrupt files to `<path>.corrupt` and returns that backup path.
    pub fn load_or_recover(path: &Path, name: &str) -> Result<(Store, Option<PathBuf>)> {
        match Self::read(path) {
            Ok(Some(store)) => Ok((store, None)),
            Ok(None) => Ok((Self::create(path, name)?, None)),
            Err(Error::Corrupt(why)) => {
                let aside = sibling(path, ".corrupt");
                let _ = std::fs::remove_file(&aside);
                std::fs::rename(path, &aside).map_err(|e| Error::Io(format!("{}: {e}", path.display())))?;
                log::warn!("peer: {why}; moved it to {} and started fresh (pairings lost)", aside.display());
                Ok((Self::create(path, name)?, Some(aside)))
            }
            Err(e) => Err(e),
        }
    }

    /// Atomic write (temp file + rename), user-only permissions on Unix.
    pub fn save(&self, path: &Path) -> Result<()> {
        let io = |e: std::io::Error| Error::Io(format!("{}: {e}", path.display()));
        let json = serde_json::to_vec_pretty(self).map_err(|e| Error::Io(e.to_string()))?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        // a name of its own: two copies of the app saving at once don't write the same file
        let unique = random::<8>().map(|b| hex(&b)).unwrap_or_default();
        let tmp = sibling(path, &format!(".{}-{unique}.tmp", std::process::id()));
        let written = (|| {
            use std::io::Write as _;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            f.write_all(&json)?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, path)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written.map_err(io)
    }

    /// Locked read-merge-write: unions peers by latest `paired_at`, excluding `removed`.
    pub fn save_merged(&mut self, path: &Path, removed: Option<&str>) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| Error::Io(format!("{}: {e}", path.display())))?;
        }
        let _lock = lock_store(path);
        if let Ok(Some(disk)) = Self::read(path)
            && disk.identity.device_id == self.identity.device_id
        {
            for theirs in disk.peers {
                if removed == Some(theirs.device_id.as_str()) {
                    continue;
                }
                let room = self.peers.len() < MAX_PEERS;
                match self.peers.iter_mut().find(|p| p.device_id == theirs.device_id) {
                    Some(mine) if theirs.paired_at > mine.paired_at => *mine = theirs,
                    Some(_) => {}
                    None if room => self.peers.push(theirs),
                    None => {}
                }
            }
        }
        self.save(path)
    }

    /// Whether this device's name is also the name of a paired device or of one of `others`
    /// (the devices found on the network), compared as [`unique_name`] compares.
    pub fn name_collides(&self, others: &[String]) -> bool {
        let mine = name_key(&self.identity.name);
        self.peers.iter().any(|p| name_key(&p.name) == mine) || others.iter().any(|n| name_key(n) == mine)
    }

    /// Updates a paired device's name (only from authenticated channel, never from an advert); returns `true` if changed.
    pub fn rename_peer(&mut self, device_id: &str, name: &str) -> bool {
        match self.peers.iter_mut().find(|p| p.device_id == device_id) {
            Some(p) if p.name != name => {
                p.name = name.to_string();
                true
            }
            _ => false,
        }
    }

    /// Sets (or clears) the address of a paired device; returns `false` if it isn't paired.
    pub fn set_address(&mut self, device_id: &str, address: Option<String>) -> bool {
        match self.peers.iter_mut().find(|p| p.device_id == device_id) {
            Some(p) => {
                p.address = address;
                true
            }
            None => false,
        }
    }

    pub fn peer(&self, device_id: &str) -> Option<&Peer> {
        self.peers.iter().find(|p| p.device_id == device_id)
    }

    /// Adds or refreshes a paired device.
    pub fn add_peer(&mut self, peer: Peer) {
        self.peers.retain(|p| p.device_id != peer.device_id);
        self.peers.push(peer);
    }

    pub fn remove_peer(&mut self, device_id: &str) -> bool {
        let before = self.peers.len();
        self.peers.retain(|p| p.device_id != device_id);
        self.peers.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_check_out_and_forgeries_dont() {
        let a = Identity::generate("A").unwrap();
        let b = Identity::generate("B").unwrap();
        let sig = a.sign(b"hello").unwrap();
        assert!(verify(&a.public_key().unwrap(), b"hello", &sig));
        assert!(!verify(&b.public_key().unwrap(), b"hello", &sig));
        assert!(!verify(&a.public_key().unwrap(), b"hellO", &sig));
        assert!(!verify("not base64!", b"hello", &sig));
        assert!(!verify(&a.public_key().unwrap(), b"hello", &sig[..10]));
    }

    #[test]
    fn the_store_round_trips_and_keeps_the_identity() {
        let dir = std::env::temp_dir().join(format!("lcc-peer-store-{}", std::process::id()));
        let path = dir.join("peers.json");
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Store::load_or_create(&path, "Tablet").unwrap();
        s.add_peer(Peer { device_id: "x".into(), name: "Desk".into(), public_key: s.identity.public_key().unwrap(), paired_at: 1, address: None });
        s.save(&path).unwrap();
        let again = Store::load_or_create(&path, "Other").unwrap();
        assert_eq!(again.identity.device_id, s.identity.device_id);
        assert_eq!(again.peers, s.peers);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn typed_addresses_and_ports_are_checked() {
        use AddressProblem::*;
        assert_eq!(parse_address("  "), Ok(None));
        for (typed, stored) in [
            ("desk.tail1234.ts.net:4711", "desk.tail1234.ts.net:4711"),
            (" 100.64.0.7:1 ", "100.64.0.7:1"),
            ("localhost:65535", "localhost:65535"),
            ("[fd7a:115c::1]:8080", "[fd7a:115c::1]:8080"),
            ("host:0042", "host:42"),
        ] {
            assert_eq!(parse_address(typed), Ok(Some(stored.to_string())), "{typed}");
        }
        for (typed, why) in [
            ("desk", Shape),
            ("fd7a::1:4711", Shape),
            ("[fd7a::1]", Shape),
            ("[fd7a::1:80", Shape),
            (":4711", Host),
            ("de sk:4711", Host),
            ("-x:80", Host),
            ("a..b:80", Host),
            ("[nope]:80", Host),
            ("desk:", Port),
            ("desk:0", Port),
            ("desk:65536", Port),
            ("desk:-1", Port),
            ("desk:+80", Port),
            ("desk:http", Port),
        ] {
            assert_eq!(parse_address(typed), Err(why), "{typed}");
        }
        assert_eq!(parse_address(&format!("{}:80", "a".repeat(300))), Err(Host));
    }

    #[test]
    fn a_damaged_store_is_an_error_not_a_panic() {
        let dir = std::env::temp_dir().join(format!("lcc-peer-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (i, bytes) in
            [&b"{"[..], b"[]", b"{\"identity\":{\"deviceId\":\"a\",\"name\":\"b\",\"secret\":\"AAAA\"}}", b"\xff\xfe"].iter().enumerate()
        {
            let path = dir.join(format!("p{i}.json"));
            std::fs::write(&path, bytes).unwrap();
            assert!(Store::load_or_create(&path, "x").is_err(), "{i}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lcc-peer-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn peer(id: &str, name: &str, paired_at: u64) -> Peer {
        Peer { device_id: id.into(), name: name.into(), public_key: "k".into(), paired_at, address: None }
    }

    /// A store that can't be used is moved aside and replaced, whatever is in it; one that is
    /// fine, or missing, is left alone.
    #[test]
    fn a_damaged_store_is_moved_aside_and_sync_starts_fresh() {
        let dir = temp_dir("recover");
        let big = vec![b' '; (MAX_FILE + 10) as usize];
        let cases: [&[u8]; 7] =
            [b"", b"{", b"[]", b"null", b"{\"identity\":{\"deviceId\":\"a\",\"name\":\"b\",\"secret\":\"AAAA\"}}", b"\xff\xfe\x00", &big];
        for (i, bytes) in cases.iter().enumerate() {
            let path = dir.join(format!("p{i}.json"));
            std::fs::write(&path, bytes).unwrap();
            let (store, lost) = Store::load_or_recover(&path, "Fresh").unwrap();
            let aside = lost.unwrap_or_else(|| panic!("case {i} wasn't reported"));
            assert_eq!(aside, dir.join(format!("p{i}.json.corrupt")));
            assert_eq!(std::fs::read(&aside).unwrap(), *bytes, "{i}");
            assert_eq!(store.identity.name, "Fresh");
            assert!(store.peers.is_empty());
            // the new file is good: loading again reports nothing and keeps the identity
            let (again, lost) = Store::load_or_recover(&path, "Other").unwrap();
            assert!(lost.is_none());
            assert_eq!(again.identity.device_id, store.identity.device_id);
        }
        let (_, lost) = Store::load_or_recover(&dir.join("new.json"), "x").unwrap();
        assert!(lost.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two copies of the app share one file: a save keeps what the other copy paired meanwhile.
    #[test]
    fn a_save_keeps_the_pairings_another_copy_wrote() {
        let dir = temp_dir("merge");
        let path = dir.join("peers.json");
        let mut one = Store::load_or_create(&path, "Desk").unwrap();
        let mut two = Store::load_or_create(&path, "Desk").unwrap();
        one.add_peer(peer("aa", "Tablet", 10));
        one.save_merged(&path, None).unwrap();
        two.add_peer(peer("bb", "Phone", 20));
        two.save_merged(&path, None).unwrap();
        let on_disk = Store::load_or_create(&path, "x").unwrap();
        assert!(on_disk.peer("aa").is_some() && on_disk.peer("bb").is_some());
        assert!(two.peer("aa").is_some(), "the saving copy learns the other's pairing");

        // of two entries for one device the later pairing wins, whichever copy holds it
        one.add_peer(peer("bb", "Phone (old)", 5));
        one.save_merged(&path, None).unwrap();
        assert_eq!(one.peer("bb").unwrap().name, "Phone");

        // unpairing removes the device although the file still lists it
        assert!(one.remove_peer("aa"));
        one.save_merged(&path, Some("aa")).unwrap();
        let on_disk = Store::load_or_create(&path, "x").unwrap();
        assert!(on_disk.peer("aa").is_none() && on_disk.peer("bb").is_some());

        // another identity's file, or junk, is not merged (and is no error)
        let mut stranger = Store { identity: Identity::generate("S").unwrap(), peers: vec![peer("cc", "C", 1)], listen_port: None };
        stranger.save_merged(&path, None).unwrap();
        assert!(stranger.peer("bb").is_none());
        std::fs::write(&path, b"{ not json").unwrap();
        one.save_merged(&path, None).unwrap();
        assert_eq!(Store::load_or_create(&path, "x").unwrap().identity.device_id, one.identity.device_id);
        // no temporary files are left behind
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name()).collect();
        assert!(left.iter().all(|n| !n.to_string_lossy().ends_with(".tmp")), "{left:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_taken_name_gets_a_number_and_stays_within_the_limit() {
        let taken = |names: &[&str]| names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(unique_name("Desk", &[]), "Desk");
        assert_eq!(unique_name("Desk", &taken(&["Tablet"])), "Desk");
        assert_eq!(unique_name("Desk", &taken(&["desk "])), "Desk 2");
        assert_eq!(unique_name("Desk", &taken(&["Desk", "Desk 2", "DESK 3"])), "Desk 4");
        assert_eq!(unique_name("", &taken(&["Device"])), "Device 2");
        // a full-length name of multi-byte characters is cut at a character boundary
        let long = "ä".repeat(MAX_NAME);
        let got = unique_name(&long, std::slice::from_ref(&long));
        assert_eq!(got.chars().count(), MAX_NAME);
        assert!(got.ends_with(" 2") && got.starts_with('ä'));
        // every name taken up to a large number: still ends, still unique, still within the limit
        let mut many: Vec<String> = (2..500).map(|n| format!("Desk {n}")).collect();
        many.push("Desk".into());
        let got = unique_name("Desk", &many);
        assert_eq!(got, "Desk 500");
        // the same with full-length names, where the number's width changes how much is cut
        let mut wide = vec![long.clone()];
        for _ in 0..120 {
            let next = unique_name(&long, &wide);
            assert!(next.chars().count() <= MAX_NAME && !wide.contains(&next), "{next}");
            wide.push(next);
        }
    }

    #[test]
    fn a_name_shared_with_another_device_is_reported() {
        let mut s = Store { identity: Identity::generate("Desk").unwrap(), peers: vec![peer("aa", "Tablet", 1)], listen_port: None };
        assert!(!s.name_collides(&[]));
        assert!(s.name_collides(&["  desk".to_string()]));
        s.peers.push(peer("bb", "DESK", 2));
        assert!(s.name_collides(&[]));
        assert!(s.rename_peer("bb", "Phone"));
        assert!(!s.rename_peer("bb", "Phone"));
        assert!(!s.rename_peer("zz", "Phone"));
        assert!(!s.name_collides(&[]));
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("  \u{7}Tab\nlet ", "D"), "Tablet");
        assert_eq!(clean_name("", "D"), "D");
        assert_eq!(clean_name(&"x".repeat(200), "D").chars().count(), MAX_NAME);
    }

    #[test]
    fn a_fifo_in_place_of_the_store_is_an_io_error_and_is_not_opened() {
        let dir = temp_dir("fifo");
        let path = dir.join("peers.json");
        if !lcc_testkit::make_fifo(&path) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let got = lcc_testkit::within(10, move || Store::read(&path)).expect("a FIFO must not be opened");
        assert!(matches!(got, Err(Error::Io(_))), "{got:?}");
    }

    #[test]
    fn a_store_at_the_size_limit_is_read_and_one_byte_over_is_corrupt() {
        let dir = temp_dir("size");
        let path = dir.join("peers.json");
        let store = Store::create(&path, "Here").unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        for (len, ok) in [(MAX_FILE - 1, true), (MAX_FILE, true), (MAX_FILE + 1, false)] {
            bytes.resize(usize::try_from(len).unwrap(), b' ');
            std::fs::write(&path, &bytes).unwrap();
            match Store::read(&path) {
                Ok(Some(s)) => assert!(ok && s.identity.device_id == store.identity.device_id, "{len}"),
                Err(Error::Corrupt(_)) => assert!(!ok, "{len}"),
                other => panic!("{len}: {other:?}"),
            }
        }
    }

    #[test]
    fn a_missing_store_is_none() {
        let dir = temp_dir("missing");
        assert!(matches!(Store::read(&dir.join("nothing.json")), Ok(None)));
    }
}
