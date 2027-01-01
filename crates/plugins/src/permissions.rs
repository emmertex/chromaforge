//! Plug-in capability requests (manifest) and user grants.
//! Effective permissions = `grant.intersect(request)`: a grant never widens what the manifest asks
//! for, with one exception by design. `certificates`, `host_keys` and `saved_servers` are
//! grant-only (a manifest can't ask for them, [`Permissions::validate`] refuses it): the user's
//! trust in one server, kept only while the manifest still reaches the host ([`Permissions::intersect`]).

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::programs::ProgramDecl;

pub const MAX_HOSTS: usize = 32;
pub const MAX_ROOTS: usize = 16;
/// The longest path a plug-in's call may name, in bytes. Well above any real path (Linux `PATH_MAX`
/// is 4,096 bytes, macOS 1,024, Windows long paths 32,767 UTF-16 units), so a longer one is refused
/// before anything walks it ([`Permissions::check_path_lent`]); `fs.*`, `watch.start` and every
/// other path of a call should check it first.
pub const MAX_CALL_PATH_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Permissions {
    #[serde(default)]
    pub catalog: bool,
    #[serde(default)]
    pub metadata_write: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub library_add: bool,
    /// Soft-delete into Recently Deleted; files on disk untouched.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub library_remove: bool,
    /// Import files/folders; plug-in's own import hooks are skipped.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub library_import: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pixels: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub crop: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub virtual_copy: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secrets: bool,
    /// HTTP(S) hosts: `api.example.com` or `*.example.com` (subdomains only).
    #[serde(default)]
    pub network: Vec<String>,
    #[serde(default)]
    pub fs: Vec<FsRoot>,
    /// Granted only by user in Plugin Manager ([`crate::Manager::set_grant_by_user`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub programs: Vec<ProgramDecl>,
    /// Grant-only trusted server certs: `"<host> <SHA-256 fingerprint>"` ([`cert_value`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub certificates: Vec<String>,
    /// SFTP hosts: `files.example.com` or `*.example.com` (subdomains only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sftp: Vec<String>,
    /// Grant-only trusted SSH host keys: `"<host>:<port> SHA256:<base64>"` ([`host_key_value`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_keys: Vec<String>,
    /// Grant-only saved upload server names, lower-case ([`saved_server_value`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub saved_servers: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub print: bool,
}

/// True if `host` (lower-case, IPv6 without brackets) is local-network: `localhost`, `.localhost`,
/// `.local`, `.home.arpa`, `.lan`, or loopback/private/link-local IP. Rejects bare single-label
/// names and non-canonical IPv4 forms (`0x7f000001`, `010.1`).
pub fn local_network_host(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let v4_local = |ip: std::net::Ipv4Addr| ip.is_loopback() || ip.is_private() || ip.is_link_local();
    if let Ok(ip) = h.parse::<std::net::Ipv4Addr>() {
        return v4_local(ip);
    }
    if let Ok(ip) = h.parse::<std::net::Ipv6Addr>() {
        let first = ip.segments().first().copied().unwrap_or(0);
        return ip.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80;
    }
    // a name of digits and dots that isn't an address is not a local name; the other spellings the C
    // library reads as an IPv4 address (`0x7f000001`, `2130706433`) end in none of the suffixes below
    host_name_ok(&h)
        && !h.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && (h == "localhost" || [".localhost", ".local", ".home.arpa", ".lan"].iter().any(|s| h.ends_with(s)))
}

/// A host as grants keep it for certificates: lower-case, an IPv6 address (no brackets) in its
/// shortest form. None when it is neither a host name nor an IP address.
fn cert_host(host: &str) -> Option<String> {
    let host = host.trim().to_ascii_lowercase();
    if let Ok(ip) = host.parse::<std::net::Ipv6Addr>() {
        return Some(ip.to_string());
    }
    single_host(&host).then_some(host)
}

/// A saved upload server's name as grants keep it ([`Permissions::saved_servers`]): trimmed and
/// ASCII lower-case (as saved names compare), 1-128 characters, no control characters. None for
/// anything else.
pub fn saved_server_value(v: &str) -> Option<String> {
    let v = v.trim().to_ascii_lowercase();
    (!v.is_empty() && v.chars().count() <= 128 && !v.chars().any(char::is_control)).then_some(v)
}

/// A trusted SSH host key's value, `"<host>:<port> SHA256:<base64>"`, checked and normalized: a
/// lower-case host name (no wildcard), a port (`:22` when left out) and the key's SHA-256
/// fingerprint as OpenSSH prints it (43 base64 characters, padding dropped). -> `(host, port,
/// fingerprint)`; `None` for anything else.
pub fn host_key_value(v: &str) -> Option<(String, u16, String)> {
    let (at, fp) = v.trim().split_once(' ')?;
    let (host, port) = match at.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().ok().filter(|p| *p != 0)?),
        None => (at, 22),
    };
    let host = host.to_ascii_lowercase();
    if host.starts_with("*.") || !valid_host_pattern(&host) {
        return None;
    }
    let b64 = fp.trim().strip_prefix("SHA256:")?.trim_end_matches('=');
    if b64.len() != 43 || !b64.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/') {
        return None;
    }
    Some((host, port, format!("SHA256:{b64}")))
}

/// [`host_key_value`] as one string: `"<host>:<port> SHA256:<base64>"`, the way grants and
/// requests keep it.
pub fn host_key_key(host: &str, port: u16, fingerprint: &str) -> Option<String> {
    host_key_value(&format!("{host}:{port} {fingerprint}")).map(|(h, p, f)| format!("{h}:{p} {f}"))
}

/// Whether `host` matches one of `patterns` (`a.example.com`, or `*.example.com` for any
/// sub-domain), ignoring ASCII case.
fn host_matches(patterns: &[String], host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    patterns.iter().any(|p| match p.strip_prefix("*.") {
        // what is in front of the domain: `<name>.` with a name ([`host_name_ok`]), so `.cdn.org` and `..cdn.org` are no sub-domains
        Some(domain) => host.strip_suffix(domain).and_then(|rest| rest.strip_suffix('.')).is_some_and(host_name_ok),
        None => *p == host,
    })
}

/// A trusted certificate's value, `"<host> <fingerprint>"`, checked and normalized: a lower-case
/// host name (no wildcard) or IP address (IPv6 without brackets, shortest form) and the SHA-256 fingerprint of the server's certificate as 32
/// upper-case hex pairs joined by colons (colons and case optional in `v`). → `(host,
/// fingerprint)`; `None` for anything else.
pub fn cert_value(v: &str) -> Option<(String, String)> {
    let (host, fp) = v.trim().split_once(' ')?;
    let host = cert_host(host)?;
    let hex: String = fp.trim().chars().filter(|c| *c != ':').collect();
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let pairs: Vec<String> = hex.to_ascii_uppercase().as_bytes().chunks(2).map(|c| String::from_utf8_lossy(c).into_owned()).collect();
    Some((host, pairs.join(":")))
}

/// [`cert_value`] as one string: `"<host> <fingerprint>"`, the way grants and requests keep it.
pub fn cert_key(host: &str, fingerprint: &str) -> Option<String> {
    cert_value(&format!("{host} {fingerprint}")).map(|(h, f)| format!("{h} {f}"))
}

/// A filesystem root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FsRoot {
    pub path: String,
    #[serde(default)]
    pub write: bool,
}

/// Whether `h` is a host name as manifests and calls spell one: lower-case letters, digits, `-` and
/// `.`, at most 253 bytes, no empty label (`a..b`) and no leading or trailing `-` or `.`. The one
/// rule, shared with the `host` setting ([`crate::manifest::host_setting`]); other host-name tests
/// of this crate (`sftp.*`'s `host_name`) should consume it.
pub fn host_name_ok(h: &str) -> bool {
    crate::manifest::host_setting(h).is_some_and(|n| n == h)
}

/// Whether `h` (lower-case) names one host a manifest can ask for: a host pattern
/// ([`valid_host_pattern`]) without a wildcard.
pub(crate) fn single_host(h: &str) -> bool {
    !h.starts_with("*.") && valid_host_pattern(h)
}

/// A host pattern of a manifest: a host name ([`host_name_ok`]) or `*.` and a host name. A name that
/// ends in digits or `0x...` is an address, and then only a canonical IPv4 address (`127.0.0.1`,
/// never `127.1`, `0x7f000001` or `2130706433`, which the resolver reads as one but a request's
/// host never spells that way) and no wildcard.
fn valid_host_pattern(h: &str) -> bool {
    let (wild, name) = match h.strip_prefix("*.") {
        Some(rest) => (true, rest),
        None => (false, h),
    };
    if !host_name_ok(name) {
        return false;
    }
    let last = name.rsplit('.').next().unwrap_or(name);
    let numeric = last.bytes().all(|b| b.is_ascii_digit()) || last.starts_with("0x");
    !numeric || (!wild && name.parse::<std::net::Ipv4Addr>().is_ok())
}

impl Permissions {
    /// Checks a requested set (from a manifest): well-formed hosts, absolute roots, within limits.
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.network.len() > MAX_HOSTS {
            return Err(format!("at most {MAX_HOSTS} network hosts"));
        }
        if let Some(h) = self.network.iter().find(|h| !valid_host_pattern(h)) {
            return Err(format!("bad network host {h:?} (lower-case host name, or *.domain)"));
        }
        if self.sftp.len() > MAX_HOSTS {
            return Err(format!("at most {MAX_HOSTS} sftp hosts"));
        }
        if let Some(h) = self.sftp.iter().find(|h| !valid_host_pattern(h)) {
            return Err(format!("bad sftp host {h:?} (lower-case host name, or *.domain)"));
        }
        if self.fs.len() > MAX_ROOTS {
            return Err(format!("at most {MAX_ROOTS} filesystem roots"));
        }
        if let Some(r) = self.fs.iter().find(|r| !Path::new(&r.path).is_absolute() || has_parent_refs(Path::new(&r.path))) {
            return Err(format!("filesystem root {:?} must be an absolute path without `..`", r.path));
        }
        // as long as a `folder` setting's path may be
        if let Some(r) = self.fs.iter().find(|r| r.path.len() > crate::manifest::MAX_FOLDER_BYTES) {
            return Err(format!(
                "filesystem root {}... is {} bytes, more than the {} a folder path may have",
                head(&r.path),
                r.path.len(),
                crate::manifest::MAX_FOLDER_BYTES
            ));
        }
        if !self.certificates.is_empty() {
            return Err("`certificates` can't be asked for: the user trusts a server's certificate when a request meets it".into());
        }
        if !self.host_keys.is_empty() {
            return Err("`hostKeys` can't be asked for: the user trusts a server's host key when an sftp call meets it".into());
        }
        if !self.saved_servers.is_empty() {
            return Err("`savedServers` can't be asked for: the user lends a saved upload server when an sftp call names it".into());
        }
        crate::programs::validate_all(&self.programs)
    }

    /// The granted program `id`, if any.
    pub fn program(&self, id: &str) -> Option<&ProgramDecl> {
        self.programs.iter().find(|p| p.id == id)
    }

    /// What both sets allow: the effective capabilities of a grant for a request.
    pub fn intersect(&self, other: &Permissions) -> Permissions {
        Permissions {
            catalog: self.catalog && other.catalog,
            metadata_write: self.metadata_write && other.metadata_write,
            library_add: self.library_add && other.library_add,
            library_remove: self.library_remove && other.library_remove,
            library_import: self.library_import && other.library_import,
            pixels: self.pixels && other.pixels,
            crop: self.crop && other.crop,
            virtual_copy: self.virtual_copy && other.virtual_copy,
            secrets: self.secrets && other.secrets,
            network: self.network.iter().filter(|h| other.network.contains(h)).cloned().collect(),
            fs: self
                .fs
                .iter()
                .filter_map(|r| other.fs.iter().find(|o| o.path == r.path).map(|o| FsRoot { path: r.path.clone(), write: r.write && o.write }))
                .collect(),
            // the requested entry, when it names no more than the granted one (`ProgramDecl::within`):
            // an update that widens where a program is found drops the grant
            programs: other.programs.iter().filter(|o| self.programs.iter().any(|p| o.within(p))).cloned().collect(),
            // a manifest asks for none: the user's trust, kept while `other` may reach the host
            certificates: self
                .certificates
                .iter()
                .filter(|c| cert_value(c).is_some_and(|(host, _)| other.may_trust_certificate(&host)))
                .cloned()
                .collect(),
            sftp: self.sftp.iter().filter(|h| other.sftp.contains(h)).cloned().collect(),
            // as certificates: kept while `other` may reach the host over SFTP
            host_keys: self.host_keys.iter().filter(|k| host_key_value(k).is_some_and(|(host, _, _)| other.allows_sftp(&host))).cloned().collect(),
            // kept while `other` asks for SFTP at all (the server's host is checked when it is used)
            saved_servers: if other.sftp.is_empty() { Vec::new() } else { self.saved_servers.clone() },
            print: self.print && other.print,
        }
    }

    /// True when nothing is allowed.
    pub fn is_empty(&self) -> bool {
        // every field named, none left to `..`: a field added to the struct stops this compiling
        let Permissions {
            catalog,
            metadata_write,
            library_add,
            library_remove,
            library_import,
            pixels,
            crop,
            virtual_copy,
            secrets,
            network,
            fs,
            programs,
            certificates,
            sftp,
            host_keys,
            saved_servers,
            print,
        } = self;
        !(*catalog
            || *metadata_write
            || *library_add
            || *library_remove
            || *library_import
            || *pixels
            || *crop
            || *virtual_copy
            || *secrets
            || *print)
            && network.is_empty()
            && fs.is_empty()
            && programs.is_empty()
            && certificates.is_empty()
            && sftp.is_empty()
            && host_keys.is_empty()
            && saved_servers.is_empty()
    }

    /// Whether the user may trust a server certificate of `host` for the plug-in: a host it may
    /// reach (`network`), or with `print` a printer on the local network ([`local_network_host`]).
    pub fn may_trust_certificate(&self, host: &str) -> bool {
        self.allows_host(host) || (self.print && local_network_host(host))
    }

    /// May the plug-in reach `host` over SFTP? Matching ignores ASCII case.
    pub fn allows_sftp(&self, host: &str) -> bool {
        host_matches(&self.sftp, host)
    }

    /// The host key fingerprints trusted for `host`:`port` (`SHA256:...`).
    pub fn host_keys_for(&self, host: &str, port: u16) -> Vec<String> {
        let host = host.to_ascii_lowercase();
        self.host_keys.iter().filter_map(|k| host_key_value(k)).filter(|(h, p, _)| *h == host && *p == port).map(|(_, _, f)| f).collect()
    }

    /// The certificate fingerprints trusted for `host` (upper-case colon form).
    pub fn certificates_for(&self, host: &str) -> Vec<String> {
        let Some(host) = cert_host(host) else { return Vec::new() };
        self.certificates.iter().filter_map(|c| cert_value(c)).filter(|(h, _)| *h == host).map(|(_, f)| f).collect()
    }

    /// Whether the user may be asked to allow `r` of a plug-in whose manifest asks for this set:
    /// one of its requests ([`Permissions::holds`], with a value for the groups that take one), or
    /// a certificate ([`cert_value`]) of a host it may reach.
    pub fn asks_for(&self, r: &Request) -> bool {
        match (r.group, r.value.as_deref()) {
            (Group::Certificate, Some(v)) => cert_value(v).is_some_and(|(host, _)| self.may_trust_certificate(&host)),
            (Group::Certificate, None) => false,
            (Group::HostKey, Some(v)) => host_key_value(v).is_some_and(|(host, _, _)| self.allows_sftp(&host)),
            (Group::HostKey, None) => false,
            (Group::SavedServer, Some(v)) => !self.sftp.is_empty() && saved_server_value(v).is_some(),
            (Group::SavedServer, None) => false,
            (g, v) => self.holds(r) && (v.is_some() || !g.has_values()),
        }
    }

    /// This set with `other`'s hosts and folders added (a folder in both: written to when either
    /// may): what the user chose in a plug-in's `folder` and `host` settings
    /// ([`crate::settings::chosen`]) on top of its grant.
    pub fn with_chosen(&self, other: &Permissions) -> Permissions {
        let mut out = self.clone();
        for h in &other.network {
            if !out.network.contains(h) {
                out.network.push(h.clone());
            }
        }
        for r in &other.fs {
            match out.fs.iter_mut().find(|f| f.path == r.path) {
                Some(f) => f.write |= r.write,
                None => out.fs.push(r.clone()),
            }
        }
        out
    }

    /// May the plug-in talk to `host`? Matching ignores ASCII case.
    pub fn allows_host(&self, host: &str) -> bool {
        host_matches(&self.network, host)
    }

    /// Resolves `path` for reading (or writing) under a granted root, or `extra` (exact files the
    /// host lends for one call, like the file an export hook post-processes). Rejects relative
    /// paths and `..`, and resolves symbolic links of the existing part so a link cannot lead
    /// out of a root. Returns the resolved path, which is the one to open.
    pub fn check_path(&self, path: &str, write: bool, extra: &[PathBuf]) -> std::result::Result<PathBuf, String> {
        self.check_path_in(path, write, extra, &[])
    }

    /// [`Permissions::check_path`], also allowing reads below `lent_dirs` (folders lent to one
    /// call for reading, like a program run's folder in `program.end`).
    pub fn check_path_in(&self, path: &str, write: bool, extra: &[PathBuf], lent_dirs: &[PathBuf]) -> std::result::Result<PathBuf, String> {
        self.check_path_lent(path, write, extra, lent_dirs, &[])
    }

    /// [`Permissions::check_path_in`], also allowing reads and writes below `write_dirs` (folders
    /// lent to one call read/write, like a `beforeImport` hook's `tmpDir`): anything inside one,
    /// never the folder itself (it can't be removed or renamed); reading lists it.
    pub fn check_path_lent(
        &self,
        path: &str,
        write: bool,
        extra: &[PathBuf],
        lent_dirs: &[PathBuf],
        write_dirs: &[PathBuf],
    ) -> std::result::Result<PathBuf, String> {
        // before anything walks it: a plug-in may send a path as long as a message
        if path.len() > MAX_CALL_PATH_BYTES {
            return Err(format!("{}...: the path is {} bytes, more than the {MAX_CALL_PATH_BYTES} a path may have", head(path), path.len()));
        }
        // a verbatim Windows path the host lent, with names joined by `/`
        let p = &crate::paths::from_plugin(path);
        if !p.is_absolute() || has_parent_refs(p) {
            return Err(format!("{path}: must be an absolute path without `..`"));
        }
        // the resolved path is what the caller opens: a link swapped into the original path after this check
        // can't redirect it (and `safe_io` checks again at open time)
        let real = resolve(p);
        if has_parent_refs(&real) {
            return Err(format!("{path}: must be an absolute path without `..`"));
        }
        if extra.iter().any(|e| resolve(e) == real) {
            return Ok(real);
        }
        if !write && lent_dirs.iter().any(|d| real.starts_with(resolve(d))) {
            return Ok(real);
        }
        if write_dirs.iter().any(|d| {
            let d = resolve(d);
            real.starts_with(&d) && (!write || real != d)
        }) {
            return Ok(real);
        }
        for root in &self.fs {
            if write && !root.write {
                continue;
            }
            // `starts_with("")` is true: a root that isn't an absolute path (a grant file edited by
            // hand) holds nothing
            let root = Path::new(&root.path);
            if root.is_absolute() && real.starts_with(resolve(root)) {
                return Ok(real);
            }
        }
        Err(format!("{path}: not inside a folder this plug-in may {}", if write { "write" } else { "read" }))
    }

    /// The granted folder that holds resolved path `real` ([`Permissions::check_path`]'s answer)
    /// for this kind of access and is itself gone, if there is one: a call into it says so instead
    /// of failing on a path. A folder that is there and grants the same access lets the call
    /// through (a stale inner folder under an outer one).
    pub fn missing_root(&self, real: &Path, write: bool) -> Option<&str> {
        let holds = |r: &&FsRoot| (!write || r.write) && real.starts_with(resolve(Path::new(&r.path)));
        if self.fs.iter().filter(holds).any(|r| root_exists(&r.path)) {
            return None;
        }
        self.fs.iter().filter(holds).find(|r| !root_exists(&r.path)).map(|r| r.path.as_str())
    }

    /// Whether resolved path `real` ([`Permissions::check_path`]'s answer) is one of the roots
    /// itself, not a path below one.
    pub fn is_root(&self, real: &Path) -> bool {
        self.fs.iter().any(|r| resolve(Path::new(&r.path)) == real)
    }
}

/// A permission group, as manifests and `plugin.revoke` name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Group {
    Catalog,
    MetadataWrite,
    LibraryAdd,
    LibraryRemove,
    LibraryImport,
    Pixels,
    Crop,
    VirtualCopy,
    Secrets,
    Network,
    Fs,
    Programs,
    /// A server certificate the user trusts for `http.request` (`"<host> <fingerprint>"`): asked
    /// about when a request meets a certificate no public authority vouches for.
    Certificate,
    /// A host the plug-in may reach over SFTP (`sftp.*`).
    Sftp,
    /// An SSH host key the user trusts for `sftp.*` (`"<host>:<port> SHA256:..."`): asked about
    /// when a call meets a server whose key isn't pinned, or changed.
    HostKey,
    /// Send files to printers (`print.*`).
    Print,
    /// Log in to an upload server the user saved (`web.saveServer`) with its saved password or key
    /// (`sftp.*`; the value is the server's name): asked about when a call names one.
    SavedServer,
}

impl Group {
    /// Every group, in the order the Plug-in Manager lists them.
    pub const ALL: [Group; 17] = [
        Group::Catalog,
        Group::MetadataWrite,
        Group::LibraryAdd,
        Group::LibraryRemove,
        Group::LibraryImport,
        Group::Pixels,
        Group::Crop,
        Group::VirtualCopy,
        Group::Secrets,
        Group::Network,
        Group::Fs,
        Group::Programs,
        Group::Certificate,
        Group::Sftp,
        Group::HostKey,
        Group::Print,
        Group::SavedServer,
    ];

    /// Its name in manifests, messages and `plugin.revoke` (`metadataWrite`).
    pub fn name(self) -> &'static str {
        match self {
            Group::Catalog => "catalog",
            Group::MetadataWrite => "metadataWrite",
            Group::LibraryAdd => "libraryAdd",
            Group::LibraryRemove => "libraryRemove",
            Group::LibraryImport => "libraryImport",
            Group::Pixels => "pixels",
            Group::Crop => "crop",
            Group::VirtualCopy => "virtualCopy",
            Group::Secrets => "secrets",
            Group::Network => "network",
            Group::Fs => "fs",
            Group::Programs => "programs",
            Group::Certificate => "certificate",
            Group::Sftp => "sftp",
            Group::HostKey => "hostKey",
            Group::Print => "print",
            Group::SavedServer => "savedServer",
        }
    }

    /// The group named `name` (as [`Group::name`] gives it).
    pub fn parse(name: &str) -> Option<Group> {
        Group::ALL.into_iter().find(|g| g.name() == name)
    }

    /// Whether its requests name a value (a host, a folder, a program).
    pub fn has_values(self) -> bool {
        matches!(self, Group::Network | Group::Fs | Group::Programs | Group::Certificate | Group::Sftp | Group::HostKey | Group::SavedServer)
    }
}

/// One thing a manifest asks for, as the user allows or denies it: a group, and for the groups that
/// take a value ([`Group::has_values`]: `network`, `fs`, `programs`, `sftp` and the grant-only
/// `certificate`, `hostKey` and `savedServer`) the host, folder, program id, `"<host> <fingerprint>"`,
/// `"<host>:<port> SHA256:..."` or server name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub group: Group,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

impl Request {
    pub fn group(group: Group) -> Request {
        Request { group, value: None }
    }

    pub fn value(group: Group, value: impl Into<String>) -> Request {
        Request { group, value: Some(value.into()) }
    }

    /// `catalog`, `network api.example.com`: how messages name it.
    pub fn describe(&self) -> String {
        match &self.value {
            Some(v) => format!("{} {v}", self.group.name()),
            None => self.group.name().to_string(),
        }
    }
}

impl std::fmt::Display for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.describe())
    }
}

impl Permissions {
    /// Each thing this set (a manifest's request) asks for, one per boolean group and one per
    /// host, folder and program.
    pub fn requests(&self) -> Vec<Request> {
        // every field named, none left to `..`: a field added to the struct stops this compiling
        let Permissions {
            catalog,
            metadata_write,
            library_add,
            library_remove,
            library_import,
            pixels,
            crop,
            virtual_copy,
            secrets,
            network,
            fs,
            programs,
            certificates,
            sftp,
            host_keys,
            saved_servers,
            print,
        } = self;
        let flags = [
            (*catalog, Group::Catalog),
            (*metadata_write, Group::MetadataWrite),
            (*library_add, Group::LibraryAdd),
            (*library_remove, Group::LibraryRemove),
            (*library_import, Group::LibraryImport),
            (*pixels, Group::Pixels),
            (*crop, Group::Crop),
            (*virtual_copy, Group::VirtualCopy),
            (*secrets, Group::Secrets),
            (*print, Group::Print),
        ];
        let mut out: Vec<Request> = flags.into_iter().filter(|(on, _)| *on).map(|(_, g)| Request::group(g)).collect();
        out.extend(network.iter().map(|h| Request::value(Group::Network, h.clone())));
        out.extend(fs.iter().map(|r| Request::value(Group::Fs, r.path.clone())));
        out.extend(programs.iter().map(|p| Request::value(Group::Programs, p.id.clone())));
        out.extend(certificates.iter().map(|c| Request::value(Group::Certificate, c.clone())));
        out.extend(sftp.iter().map(|h| Request::value(Group::Sftp, h.clone())));
        out.extend(host_keys.iter().map(|k| Request::value(Group::HostKey, k.clone())));
        out.extend(saved_servers.iter().map(|n| Request::value(Group::SavedServer, n.clone())));
        out
    }

    /// Whether this set holds `r` (any value of its group when `r` names none).
    pub fn holds(&self, r: &Request) -> bool {
        let v = r.value.as_deref();
        match r.group {
            Group::Catalog => self.catalog,
            Group::MetadataWrite => self.metadata_write,
            Group::LibraryAdd => self.library_add,
            Group::LibraryRemove => self.library_remove,
            Group::LibraryImport => self.library_import,
            Group::Pixels => self.pixels,
            Group::Crop => self.crop,
            Group::VirtualCopy => self.virtual_copy,
            Group::Secrets => self.secrets,
            Group::Print => self.print,
            Group::Network => v.map_or(!self.network.is_empty(), |v| self.network.iter().any(|h| h == v)),
            Group::Fs => v.map_or(!self.fs.is_empty(), |v| self.fs.iter().any(|f| f.path == v)),
            Group::Programs => v.map_or(!self.programs.is_empty(), |v| self.programs.iter().any(|p| p.id == v)),
            Group::Certificate => match v {
                None => !self.certificates.is_empty(),
                Some(v) => cert_value(v).is_some_and(|c| self.certificates.iter().any(|h| cert_value(h).as_ref() == Some(&c))),
            },
            Group::Sftp => v.map_or(!self.sftp.is_empty(), |v| self.sftp.iter().any(|h| h == v)),
            Group::HostKey => match v {
                None => !self.host_keys.is_empty(),
                Some(v) => host_key_value(v).is_some_and(|k| self.host_keys.iter().any(|h| host_key_value(h).as_ref() == Some(&k))),
            },
            Group::SavedServer => match v {
                None => !self.saved_servers.is_empty(),
                Some(v) => saved_server_value(v).is_some_and(|n| self.saved_servers.contains(&n)),
            },
        }
    }

    /// This set plus `r`, as `requested` (the manifest) asks for it: a folder with its `write`, a
    /// program with its entry. What `requested` doesn't ask for is not added; `r`'s own entries
    /// (every value of its group when it names none) are replaced, so `r` not asked for is
    /// [`Permissions::without`].
    pub fn with(&self, r: &Request, requested: &Permissions) -> Permissions {
        let mut out = self.without(r);
        let v = r.value.as_deref();
        match r.group {
            Group::Catalog => out.catalog = requested.catalog,
            Group::MetadataWrite => out.metadata_write = requested.metadata_write,
            Group::LibraryAdd => out.library_add = requested.library_add,
            Group::LibraryRemove => out.library_remove = requested.library_remove,
            Group::LibraryImport => out.library_import = requested.library_import,
            Group::Pixels => out.pixels = requested.pixels,
            Group::Crop => out.crop = requested.crop,
            Group::VirtualCopy => out.virtual_copy = requested.virtual_copy,
            Group::Secrets => out.secrets = requested.secrets,
            Group::Print => out.print = requested.print,
            Group::Network => out.network.extend(requested.network.iter().filter(|h| v.is_none_or(|v| *h == v)).cloned()),
            Group::Fs => out.fs.extend(requested.fs.iter().filter(|f| v.is_none_or(|v| f.path == v)).cloned()),
            Group::Programs => out.programs.extend(requested.programs.iter().filter(|p| v.is_none_or(|v| p.id == v)).cloned()),
            // the user's trust in one server's certificate, for a host the manifest may reach
            Group::Certificate => {
                if let Some((host, fp)) = v.and_then(cert_value).filter(|(host, _)| requested.may_trust_certificate(host)) {
                    out.certificates.push(format!("{host} {fp}"));
                }
            }
            Group::Sftp => out.sftp.extend(requested.sftp.iter().filter(|h| v.is_none_or(|v| *h == v)).cloned()),
            // the user's trust in one server's host key, for a host the manifest may reach over SFTP
            Group::HostKey => {
                if let Some((host, port, fp)) = v.and_then(host_key_value).filter(|(host, _, _)| requested.allows_sftp(host)) {
                    out.host_keys.push(format!("{host}:{port} {fp}"));
                }
            }
            // the user lends one saved server's login, to a plug-in that asks for SFTP
            Group::SavedServer => {
                if let Some(name) = v.and_then(saved_server_value).filter(|_| !requested.sftp.is_empty()) {
                    out.saved_servers.push(name);
                }
            }
        }
        out
    }

    /// This set without `r` (every value of its group when `r` names none).
    pub fn without(&self, r: &Request) -> Permissions {
        let mut out = self.clone();
        let v = r.value.as_deref();
        match r.group {
            Group::Catalog => out.catalog = false,
            Group::MetadataWrite => out.metadata_write = false,
            Group::LibraryAdd => out.library_add = false,
            Group::LibraryRemove => out.library_remove = false,
            Group::LibraryImport => out.library_import = false,
            Group::Pixels => out.pixels = false,
            Group::Crop => out.crop = false,
            Group::VirtualCopy => out.virtual_copy = false,
            Group::Secrets => out.secrets = false,
            Group::Print => out.print = false,
            Group::Network => out.network.retain(|h| v.is_some_and(|v| h != v)),
            Group::Fs => out.fs.retain(|f| v.is_some_and(|v| f.path != v)),
            Group::Programs => out.programs.retain(|p| v.is_some_and(|v| p.id != v)),
            // every one without a value; one that isn't a certificate takes none away
            Group::Certificate => match v {
                None => out.certificates.clear(),
                Some(v) => {
                    let gone = cert_value(v);
                    out.certificates.retain(|c| gone.is_none() || cert_value(c) != gone);
                }
            },
            Group::Sftp => out.sftp.retain(|h| v.is_some_and(|v| h != v)),
            Group::HostKey => match v {
                None => out.host_keys.clear(),
                Some(v) => {
                    let gone = host_key_value(v);
                    out.host_keys.retain(|k| gone.is_none() || host_key_value(k) != gone);
                }
            },
            Group::SavedServer => match v {
                None => out.saved_servers.clear(),
                Some(v) => {
                    let gone = saved_server_value(v);
                    out.saved_servers.retain(|n| gone.as_ref() != Some(n));
                }
            },
        }
        out
    }

    /// The first thing `self` holds that `granted` doesn't (a folder's `write` and a program's
    /// wider entry count as more): what a grant from a command may not add.
    pub fn more_than(&self, granted: &Permissions) -> Option<Request> {
        // every field named, none left to `..`: a field added to the struct stops this compiling,
        // so none is left out of the check that keeps a command's grant from adding to a plug-in's
        let Permissions {
            catalog,
            metadata_write,
            library_add,
            library_remove,
            library_import,
            pixels,
            crop,
            virtual_copy,
            secrets,
            network,
            fs,
            programs,
            certificates,
            sftp,
            host_keys,
            saved_servers,
            print,
        } = self;
        let flags = [
            (*catalog && !granted.catalog, Group::Catalog),
            (*metadata_write && !granted.metadata_write, Group::MetadataWrite),
            (*library_add && !granted.library_add, Group::LibraryAdd),
            (*library_remove && !granted.library_remove, Group::LibraryRemove),
            (*library_import && !granted.library_import, Group::LibraryImport),
            (*pixels && !granted.pixels, Group::Pixels),
            (*crop && !granted.crop, Group::Crop),
            (*virtual_copy && !granted.virtual_copy, Group::VirtualCopy),
            (*secrets && !granted.secrets, Group::Secrets),
            (*print && !granted.print, Group::Print),
        ];
        if let Some((_, g)) = flags.into_iter().find(|(more, _)| *more) {
            return Some(Request::group(g));
        }
        if let Some(h) = network.iter().find(|h| !granted.network.contains(h)) {
            return Some(Request::value(Group::Network, h.clone()));
        }
        if let Some(f) = fs.iter().find(|f| !granted.fs.iter().any(|g| g.path == f.path && (g.write || !f.write))) {
            return Some(Request::value(Group::Fs, f.path.clone()));
        }
        if let Some(p) = programs.iter().find(|p| !granted.programs.iter().any(|g| p.within(g))) {
            return Some(Request::value(Group::Programs, p.id.clone()));
        }
        if let Some(c) = certificates.iter().find(|c| !granted.holds(&Request::value(Group::Certificate, (*c).clone()))) {
            return Some(Request::value(Group::Certificate, c.clone()));
        }
        if let Some(h) = sftp.iter().find(|h| !granted.sftp.contains(h)) {
            return Some(Request::value(Group::Sftp, h.clone()));
        }
        if let Some(k) = host_keys.iter().find(|k| !granted.holds(&Request::value(Group::HostKey, (*k).clone()))) {
            return Some(Request::value(Group::HostKey, k.clone()));
        }
        saved_servers
            .iter()
            .find(|n| !granted.holds(&Request::value(Group::SavedServer, (*n).clone())))
            .map(|n| Request::value(Group::SavedServer, n.clone()))
    }

    /// This set without the folders `refused` names.
    pub fn without_refused(&self, refused: impl Fn(&str) -> bool) -> Permissions {
        let mut out = self.clone();
        out.fs.retain(|f| !refused(&f.path));
        out
    }

    /// This set without the certificates and host keys of hosts it (with `chosen`, the hosts the
    /// user picked in its settings) no longer reaches: what a revoked or denied host leaves behind.
    /// Each entry is the user's trust in one fingerprint, to be decided again if the host is allowed
    /// again, not restored with it.
    pub fn without_unreachable(&self, chosen: &Permissions) -> Permissions {
        let reach = self.with_chosen(chosen);
        let mut out = self.clone();
        out.certificates.retain(|c| cert_value(c).is_some_and(|(host, _)| reach.may_trust_certificate(&host)));
        out.host_keys.retain(|k| host_key_value(k).is_some_and(|(host, _, _)| reach.allows_sftp(&host)));
        out
    }
}

/// Why folder `root` can't be granted: it holds one of `protected` (the settings folder, the
/// plug-ins folder) or lies inside `plugins` (the plug-ins folder). A plug-in that could write
/// there could rewrite its own grant or another plug-in's module. Compared both as written and with
/// symbolic links resolved.
pub fn refused_root(root: &str, protected: &[PathBuf], plugins: Option<&Path>) -> Option<String> {
    let root = Path::new(root);
    let (lexical, real) = (root.to_path_buf(), resolve(root));
    let holds = |p: &Path| lexical.as_path() == p || p.starts_with(&lexical) || resolve(p).starts_with(&real);
    if let Some(p) = protected.iter().find(|p| holds(p)) {
        return Some(format!("it holds {}, where the app keeps its settings and plug-ins", p.display()));
    }
    let plugins = plugins?;
    (root.starts_with(plugins) || real.starts_with(resolve(plugins))).then(|| format!("it is inside the plug-ins folder {}", plugins.display()))
}

fn has_parent_refs(p: &Path) -> bool {
    p.components().any(|c| matches!(c, Component::ParentDir))
}

/// The start of `text` for a message: a path can be as long as a message.
fn head(text: &str) -> String {
    text.chars().take(64).collect()
}

/// `p` with its longest existing prefix canonicalised (symbolic links resolved) and the missing
/// rest appended. A path over [`MAX_CALL_PATH_BYTES`] is returned as it is (nothing can open it).
fn resolve(p: &Path) -> PathBuf {
    resolve_with(p, |q| q.canonicalize().ok())
}

/// [`resolve`] with `canon` (`Path::canonicalize`, `None` when it fails) as the look at the disk.
/// The whole path first, the common case; else a binary search over the number of leading
/// components, since if a prefix can be canonicalised so can every shorter one: about `log2(n)`
/// looks for `n` components, whatever the path, where stepping up one component at a time copied
/// the path once per step.
fn resolve_with(p: &Path, mut canon: impl FnMut(&Path) -> Option<PathBuf>) -> PathBuf {
    if p.as_os_str().len() > MAX_CALL_PATH_BYTES {
        return p.to_path_buf();
    }
    if let Some(c) = canon(p) {
        return c;
    }
    let parts: Vec<Component> = p.components().collect();
    // `lo` leading components are known to exist (0: none known), `hi` is known not to
    let (mut lo, mut hi) = (0usize, parts.len());
    let mut found = None;
    while hi.saturating_sub(lo) > 1 {
        let mid = lo + (hi - lo) / 2;
        match canon(&parts.iter().take(mid).collect::<PathBuf>()) {
            Some(c) => (lo, found) = (mid, Some(c)),
            None => hi = mid,
        }
    }
    let Some(mut out) = found else { return p.to_path_buf() };
    for rest in parts.iter().skip(lo) {
        out.push(rest);
    }
    out
}

/// Whether a granted folder is there. A folder that can't be looked at (a permission error)
/// counts as there: it is not known to be gone.
pub(crate) fn root_exists(path: &str) -> bool {
    Path::new(path).try_exists().unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_match_exactly_or_by_subdomain() {
        let p = Permissions { network: vec!["api.example.com".into(), "*.cdn.org".into()], ..Default::default() };
        assert!(p.allows_host("api.example.com"));
        assert!(p.allows_host("API.example.com"));
        assert!(!p.allows_host("evil.api.example.com"));
        assert!(!p.allows_host("example.com"));
        assert!(p.allows_host("a.cdn.org"));
        assert!(!p.allows_host("cdn.org"));
        assert!(!p.allows_host("evilcdn.org"));
    }

    /// A folder lent read/write: anything below it may be read and written, the folder itself
    /// only read; nothing outside it, and no `..` out of it.
    #[test]
    fn a_folder_lent_read_write_reaches_below_it_only() {
        let base = std::env::temp_dir().join(format!("lcc-plugins-lent-rw-{}", std::process::id()));
        let tmp = base.join("tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        let p = Permissions::default();
        let dirs = [tmp.clone()];
        let at = |rest: &str| tmp.join(rest).display().to_string();
        assert!(p.check_path_lent(&at("a.dng"), true, &[], &[], &dirs).is_ok());
        assert!(p.check_path_lent(&at("sub/a.dng"), true, &[], &[], &dirs).is_ok());
        assert!(p.check_path_lent(&tmp.display().to_string(), false, &[], &[], &dirs).is_ok());
        assert!(p.check_path_lent(&tmp.display().to_string(), true, &[], &[], &dirs).is_err());
        assert!(p.check_path_lent(&base.join("out.dng").display().to_string(), true, &[], &[], &dirs).is_err());
        assert!(p.check_path_lent(&format!("{}/../out.dng", tmp.display()), true, &[], &[], &dirs).is_err());
        assert!(p.check_path_lent("tmp/a.dng", true, &[], &[], &dirs).is_err());
        // a folder lent for reading only is never written
        assert!(p.check_path_lent(&at("a.dng"), true, &[], &dirs, &[]).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn intersection_never_widens() {
        let req = Permissions {
            catalog: true,
            network: vec!["a.com".into()],
            fs: vec![FsRoot { path: "/x".into(), write: true }],
            sftp: vec!["*.files.org".into()],
            ..Default::default()
        };
        let key = "A".repeat(43);
        let grant = Permissions {
            catalog: true,
            metadata_write: true,
            library_add: true,
            library_remove: true,
            library_import: true,
            pixels: true,
            crop: true,
            virtual_copy: true,
            secrets: true,
            network: vec!["a.com".into(), "b.com".into()],
            fs: vec![FsRoot { path: "/x".into(), write: false }],
            programs: vec![],
            certificates: vec![format!("a.com {}", "AB:".repeat(31) + "AB"), format!("c.com {}", "AB".repeat(32))],
            sftp: vec!["*.files.org".into(), "other.org".into()],
            host_keys: vec![format!("nas.files.org:22 SHA256:{key}"), format!("other.org:22 SHA256:{key}")],
            saved_servers: vec!["box".into()],
            print: true,
        };
        let e = grant.intersect(&req);
        assert!(!e.print, "the request doesn't ask for print");
        assert_eq!(e.sftp, vec!["*.files.org".to_string()]);
        assert_eq!(e.host_keys, vec![format!("nas.files.org:22 SHA256:{key}")], "a host key stays only for a host the request may reach");
        assert_eq!(e.saved_servers, vec!["box".to_string()], "a lent saved server stays while the request asks for sftp");
        assert!(e.catalog && !e.metadata_write && !e.library_add && !e.library_import && !e.pixels && !e.crop && !e.virtual_copy && !e.secrets);
        assert_eq!(e.network, vec!["a.com".to_string()]);
        assert_eq!(e.fs, vec![FsRoot { path: "/x".into(), write: false }]);
        // a certificate stays only for a host the request may reach
        assert_eq!(e.certificates.len(), 1);
        assert!(e.certificates[0].starts_with("a.com "));
    }

    #[test]
    fn host_key_values_are_checked_and_normalized() {
        let b64 = "x".repeat(42) + "Q";
        let fp = format!("SHA256:{b64}");
        assert_eq!(host_key_value(&format!("NAS.local {fp}")), Some(("nas.local".into(), 22, fp.clone())));
        assert_eq!(host_key_value(&format!("nas.local:2222 {fp}=")), Some(("nas.local".into(), 2222, fp.clone())));
        for bad in [
            String::new(),
            "nas.local".into(),
            format!("*.nas.local {fp}"),
            format!("nas.local:0 {fp}"),
            format!("nas.local:70000 {fp}"),
            format!("nas.local:x {fp}"),
            format!("nas local {fp}"),
            format!("nas.local SHA256:{}", "x".repeat(42)),
            format!("nas.local SHA1:{b64}"),
            format!("nas.local SHA256:{}", "\u{e9}".repeat(43)),
            format!("nas.local SHA256:{}", "-".repeat(43)),
        ] {
            assert!(host_key_value(&bad).is_none(), "{bad:?}");
        }
        let req = Permissions { sftp: vec!["nas.local".into()], ..Default::default() };
        let r = Request::value(Group::HostKey, format!("nas.local:2222 {fp}"));
        assert!(req.asks_for(&r));
        assert!(req.asks_for(&Request::value(Group::Sftp, "nas.local")));
        assert!(!req.asks_for(&Request::value(Group::HostKey, format!("other.org {fp}"))));
        assert!(!req.asks_for(&Request::group(Group::HostKey)));
        let g = Permissions::default().with(&r, &req);
        assert!(g.holds(&r) && g.host_keys_for("NAS.local", 2222) == vec![fp.clone()] && g.host_keys_for("nas.local", 22).is_empty());
        assert!(!g.without(&r).holds(&r));
        assert!(g.without(&Request::group(Group::HostKey)).host_keys.is_empty());
        assert_eq!(g.more_than(&Permissions::default()), Some(Request::value(Group::HostKey, host_key_key("nas.local", 2222, &fp).unwrap())));
        assert!(Permissions { host_keys: vec![format!("nas.local {fp}")], ..Default::default() }.validate().is_err(), "a manifest can't ask");
        assert!(Permissions { sftp: vec!["Bad Host".into()], ..Default::default() }.validate().is_err());
        assert!(req.validate().is_ok());
        let sftp = Permissions::default().with(&Request::value(Group::Sftp, "nas.local"), &req);
        assert!(sftp.allows_sftp("NAS.local") && !sftp.allows_host("nas.local"), "sftp hosts aren't network hosts");
        assert_eq!(Group::parse("hostKey"), Some(Group::HostKey));
        assert_eq!(Group::parse("sftp"), Some(Group::Sftp));
    }

    #[test]
    fn printers_on_the_local_network_need_only_print() {
        for local in [
            "localhost",
            "Office-Printer.local",
            "hp.home.arpa",
            "epson.lan",
            "127.0.0.1",
            "10.0.0.7",
            "172.20.1.1",
            "192.168.1.20",
            "169.254.3.4",
            "::1",
            "fd12::5",
            "fe80::1",
        ] {
            assert!(local_network_host(local), "{local}");
        }
        for far in [
            "",
            "example.com",
            "printer.example.com",
            "8.8.8.8",
            "172.32.0.1",
            "2001:db8::1",
            "10.1",
            "a b",
            "evil.local.example.org",
            "*.local",
            "printer",
            "0x08080808",
            "0x7f000001",
            "0x7f.1",
            "017700000001",
            "2130706433",
        ] {
            assert!(!local_network_host(far), "{far}");
        }
        let fp = "cd".repeat(32);
        let req = Permissions { print: true, ..Default::default() };
        let local = Request::value(Group::Certificate, format!("192.168.1.20 {fp}"));
        assert!(req.asks_for(&local) && req.asks_for(&Request::group(Group::Print)));
        assert!(!req.asks_for(&Request::value(Group::Certificate, format!("printer.example.com {fp}"))), "not local, not a network host");
        assert!(!Permissions::default().asks_for(&local));
        let g = Permissions::default().with(&local, &req).with(&Request::group(Group::Print), &req);
        assert!(g.print && g.holds(&local) && g.certificates_for("192.168.1.20").len() == 1);
        assert_eq!(g.intersect(&req), g, "kept while the manifest asks for print");
        let without = g.intersect(&Permissions::default());
        assert!(!without.print && without.certificates.is_empty(), "taken with print");
        assert!(!g.without(&Request::group(Group::Print)).print);
        assert_eq!(g.more_than(&Permissions::default()), Some(Request::group(Group::Print)));
        assert!(!g.is_empty());
        assert_eq!(Group::parse("print"), Some(Group::Print));
    }

    #[test]
    fn certificate_values_are_checked_and_normalized() {
        let fp = "ab".repeat(32);
        let (host, f) = cert_value(&format!("NAS.local {fp}")).unwrap();
        assert_eq!(host, "nas.local");
        assert_eq!(f, "AB:".repeat(31) + "AB");
        for bad in [
            String::new(),
            "nas.local".into(),
            format!("*.nas.local {fp}"),
            format!("nas local {fp}"),
            format!("nas.local {}", "ab".repeat(31)),
            format!("nas.local {}", "zz".repeat(32)),
            format!("nas.local {}", "\u{e9}".repeat(32)),
            format!("bad_host {fp}"),
        ] {
            assert!(cert_value(&bad).is_none(), "{bad:?}");
        }
        let req = Permissions { network: vec!["nas.local".into()], ..Default::default() };
        let r = Request::value(Group::Certificate, format!("nas.local {fp}"));
        assert!(req.asks_for(&r));
        assert!(!req.asks_for(&Request::value(Group::Certificate, format!("other.org {fp}"))));
        assert!(!req.asks_for(&Request::group(Group::Certificate)));
        let g = Permissions::default().with(&r, &req);
        assert!(g.holds(&r) && g.certificates_for("NAS.local") == vec!["AB:".repeat(31) + "AB"]);
        assert!(!g.without(&r).holds(&r));
        let key = cert_key("nas.local", &fp).unwrap();
        assert_eq!(g.more_than(&Permissions::default()), Some(Request::value(Group::Certificate, key)));
        assert!(Permissions { certificates: vec![format!("nas.local {fp}")], ..Default::default() }.validate().is_err(), "a manifest can't ask");
        // an IPv6 printer: the address in its shortest form, the fingerprint after the space
        for (given, kept) in [("fe80::1", "fe80::1"), ("FD12:0:0::5", "fd12::5"), ("::1", "::1")] {
            assert_eq!(cert_value(&format!("{given} {fp}")).map(|(h, _)| h), Some(kept.to_string()), "{given}");
        }
        assert!(cert_value(&format!("[fe80::1] {fp}")).is_none(), "no brackets");
        let print = Permissions { print: true, ..Default::default() };
        let v6 = Request::value(Group::Certificate, cert_key("FE80:0::1", &fp).unwrap());
        assert!(print.asks_for(&v6));
        let g = Permissions::default().with(&v6, &print);
        assert!(g.holds(&v6) && g.certificates_for("fe80::1").len() == 1 && g.certificates_for("FE80:0:0::1").len() == 1);
        assert!(g.certificates_for("fe80::2").is_empty() && g.certificates_for("not a host").is_empty());
        assert_eq!(g.intersect(&print), g);
    }

    #[test]
    fn saved_servers_are_lent_by_name_to_a_plugin_that_asks_for_sftp() {
        let req = Permissions { sftp: vec!["*.example.com".into()], ..Default::default() };
        let r = Request::value(Group::SavedServer, "  My NAS ");
        assert!(req.asks_for(&r));
        assert!(!req.asks_for(&Request::group(Group::SavedServer)));
        assert!(!req.asks_for(&Request::value(Group::SavedServer, "")));
        assert!(!req.asks_for(&Request::value(Group::SavedServer, "a\nb")));
        assert!(!req.asks_for(&Request::value(Group::SavedServer, "x".repeat(129))));
        assert!(!Permissions::default().asks_for(&r), "no sftp asked for");
        let g = Permissions::default().with(&r, &req);
        assert_eq!(g.saved_servers, vec!["my nas".to_string()]);
        assert!(g.holds(&Request::value(Group::SavedServer, "MY NAS")) && !g.holds(&Request::value(Group::SavedServer, "other")));
        assert_eq!(g.requests(), vec![Request::value(Group::SavedServer, "my nas")]);
        assert_eq!(g.intersect(&req), g);
        assert!(g.intersect(&Permissions::default()).saved_servers.is_empty(), "taken with sftp");
        assert!(g.without(&Request::value(Group::SavedServer, "My Nas")).saved_servers.is_empty());
        assert!(g.without(&Request::group(Group::SavedServer)).saved_servers.is_empty());
        assert_eq!(g.more_than(&Permissions::default()), Some(Request::value(Group::SavedServer, "my nas")));
        assert!(Permissions::default().with(&r, &Permissions::default()).saved_servers.is_empty());
        assert!(Permissions { saved_servers: vec!["x".into()], ..Default::default() }.validate().is_err(), "a manifest can't ask");
        assert!(!g.is_empty());
        assert_eq!(Group::parse("savedServer"), Some(Group::SavedServer));
        let v = serde_json::to_value(&g).unwrap();
        assert_eq!(v["savedServers"][0], "my nas");
        assert!(serde_json::to_value(Permissions::default()).unwrap().get("savedServers").is_none());
    }

    #[test]
    fn paths_stay_inside_roots() {
        let dir = std::env::temp_dir().join(format!("lcc-plugins-perm-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("in")).unwrap();
        let root = dir.join("in");
        let p = Permissions { fs: vec![FsRoot { path: root.display().to_string(), write: false }], ..Default::default() };
        let inside = root.join("a/b.txt");
        assert!(p.check_path(&inside.display().to_string(), false, &[]).is_ok());
        assert!(p.check_path(&inside.display().to_string(), true, &[]).is_err(), "read-only root");
        assert!(p.check_path(&dir.join("out.txt").display().to_string(), false, &[]).is_err());
        assert!(p.check_path(&format!("{}/../out.txt", root.display()), false, &[]).is_err());
        assert!(p.check_path("relative.txt", false, &[]).is_err());
        let lent = dir.join("export.jpg");
        assert!(p.check_path(&lent.display().to_string(), true, std::slice::from_ref(&lent)).is_ok());
        #[cfg(unix)]
        {
            let link = root.join("escape");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&dir, &link).unwrap();
            assert!(p.check_path(&link.join("out.txt").display().to_string(), false, &[]).is_err(), "a link can't lead out");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_rejects_bad_requests() {
        assert!(Permissions { network: vec!["Bad Host".into()], ..Default::default() }.validate().is_err());
        assert!(Permissions { fs: vec![FsRoot { path: "rel".into(), write: false }], ..Default::default() }.validate().is_err());
        assert!(Permissions { network: vec!["*.ok.com".into()], ..Default::default() }.validate().is_ok());
    }

    /// `*.domain` takes any sub-domain with a name: not the domain itself, and not an empty first
    /// label (`.cdn.org`), which is the boundary `rest.len() > 1` draws.
    #[test]
    fn a_wildcard_needs_a_non_empty_label_in_front() {
        let p = vec!["*.cdn.org".to_string()];
        assert!(host_matches(&p, "a.cdn.org"));
        assert!(host_matches(&p, "a.b.cdn.org"), "deeper names are sub-domains too");
        assert!(host_matches(&p, "A.CDN.org"));
        assert!(!host_matches(&p, ".cdn.org"), "an empty label is no sub-domain");
        assert!(!host_matches(&p, "..cdn.org"));
        assert!(!host_matches(&p, "cdn.org"));
        assert!(!host_matches(&p, "acdn.org"));
        assert!(!host_matches(&p, ""));
        assert!(!host_matches(&p, "a.cdn.org.evil.com"));
    }

    fn hosts(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("h{i}.example.com")).collect()
    }

    /// An absolute path's start on this platform (`/x` is not absolute on Windows).
    const ROOT: &str = if cfg!(windows) { "C:/" } else { "/" };

    fn roots(n: usize) -> Vec<FsRoot> {
        (0..n).map(|i| FsRoot { path: format!("{ROOT}r{i}"), write: false }).collect()
    }

    /// The limits sit where `MAX_HOSTS` / `MAX_ROOTS` say: the cap itself is allowed, one more isn't.
    #[test]
    fn validate_limits_hold_at_the_cap_and_one_over() {
        let net = |n| Permissions { network: hosts(n), ..Default::default() };
        let sftp = |n| Permissions { sftp: hosts(n), ..Default::default() };
        let fs = |n| Permissions { fs: roots(n), ..Default::default() };
        assert!(net(MAX_HOSTS - 1).validate().is_ok() && net(MAX_HOSTS).validate().is_ok());
        assert!(net(MAX_HOSTS + 1).validate().is_err());
        assert!(sftp(MAX_HOSTS - 1).validate().is_ok() && sftp(MAX_HOSTS).validate().is_ok());
        assert!(sftp(MAX_HOSTS + 1).validate().is_err());
        assert!(fs(MAX_ROOTS - 1).validate().is_ok() && fs(MAX_ROOTS).validate().is_ok());
        assert!(fs(MAX_ROOTS + 1).validate().is_err());
        // the length of one host, at 253 bytes
        let label = |n: usize| format!("{}.{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(n));
        assert_eq!(label(61).len(), 253);
        assert!(Permissions { network: vec![label(61)], ..Default::default() }.validate().is_ok());
        assert!(Permissions { network: vec![label(62)], ..Default::default() }.validate().is_err(), "254 bytes");
        // the length of one root: a folder setting's limit
        let long = |n: usize| format!("{ROOT}{}", "a".repeat(n - ROOT.len()));
        let max = crate::manifest::MAX_FOLDER_BYTES;
        let one = |path: String| Permissions { fs: vec![FsRoot { path, write: false }], ..Default::default() };
        assert!(one(long(max)).validate().is_ok());
        let e = one(long(max + 1)).validate().unwrap_err();
        assert!(e.contains(&(max + 1).to_string()) && e.len() < 400, "says the size, doesn't echo the path: {e}");
        // the root itself and a trailing slash are roots like any other
        assert!(one(ROOT.into()).validate().is_ok() && one(format!("{ROOT}a/")).validate().is_ok());
        assert!(one(String::new()).validate().is_err());
    }

    /// One host-name rule for the manifest's patterns, the local-network test and the `host`
    /// setting: the same inputs get the same answer.
    #[test]
    fn every_host_name_test_agrees() {
        for (h, ok) in [
            ("a.example.com", true),
            ("localhost", true),
            ("a-b.example.com", true),
            ("xn--bcher-kva.example", true),
            ("127.0.0.1", true),
            ("", false),
            ("a..b", false),
            ("-a.example.com", false),
            ("a.example.com-", false),
            (".a.example.com", false),
            ("a.example.com.", false),
            ("A.example.com", false),
            ("a b.example.com", false),
            ("a_b.example.com", false),
            ("a:8080", false),
            ("\u{e9}.example.com", false),
        ] {
            assert_eq!(host_name_ok(h), ok, "{h:?}");
            assert_eq!(valid_host_pattern(h), ok, "{h:?} as a pattern");
            assert_eq!(valid_host_pattern(&format!("*.{h}")), ok && h != "127.0.0.1", "*.{h:?}");
            assert_eq!(crate::manifest::host_setting(h).as_deref() == Some(h), ok, "{h:?} as a host setting");
            if !ok {
                assert!(!local_network_host(h), "{h:?}");
            }
        }
        assert!(local_network_host("printer.local") && local_network_host("a-b.lan"));
        assert!(!local_network_host("a..lan") && !local_network_host("-a.lan"), "an empty or hyphen-edged label is no name");
    }

    /// An address a manifest pattern may name is the canonical one: `127.1`, `0x7f000001` and
    /// `2130706433` are read as loopback by a resolver but never match a request's host.
    #[test]
    fn host_patterns_that_are_addresses_are_canonical() {
        for ok in ["127.0.0.1", "10.0.0.7", "a.example.com", "example.com", "v1.example.com", "a1.b2"] {
            assert!(valid_host_pattern(ok), "{ok}");
        }
        for bad in ["127.1", "0x7f000001", "0x7f.1", "2130706433", "1.2.3.4.5", "256.1.1.1", "010.1.1.1", "host.123", "*.127.0.0.1", "*.127.1"] {
            assert!(!valid_host_pattern(bad), "{bad}");
        }
    }

    /// Every field of the struct has a group, and every group a field: JSON keys of a set holding
    /// everything are exactly the keys named here, so a field added without a group (or a group
    /// without a field) fails this test as it fails the exhaustive destructuring.
    #[test]
    fn every_field_has_a_group() {
        let key = "A".repeat(43);
        let all = Permissions {
            catalog: true,
            metadata_write: true,
            library_add: true,
            library_remove: true,
            library_import: true,
            pixels: true,
            crop: true,
            virtual_copy: true,
            secrets: true,
            network: vec!["a.example.com".into()],
            fs: vec![FsRoot { path: "/x".into(), write: true }],
            programs: vec![serde_json::from_value(serde_json::json!({"id": "p", "name": "P", "linuxExe": "p"})).unwrap()],
            certificates: vec![cert_key("a.example.com", &"ab".repeat(32)).unwrap()],
            sftp: vec!["f.example.com".into()],
            host_keys: vec![host_key_key("f.example.com", 22, &format!("SHA256:{key}")).unwrap()],
            saved_servers: vec!["box".into()],
            print: true,
        };
        let json = serde_json::to_value(&all).unwrap();
        let mut keys: Vec<&str> = json.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        // the field's JSON key and the group that holds it
        let by_key = [
            ("catalog", Group::Catalog),
            ("metadataWrite", Group::MetadataWrite),
            ("libraryAdd", Group::LibraryAdd),
            ("libraryRemove", Group::LibraryRemove),
            ("libraryImport", Group::LibraryImport),
            ("pixels", Group::Pixels),
            ("crop", Group::Crop),
            ("virtualCopy", Group::VirtualCopy),
            ("secrets", Group::Secrets),
            ("network", Group::Network),
            ("fs", Group::Fs),
            ("programs", Group::Programs),
            ("certificates", Group::Certificate),
            ("sftp", Group::Sftp),
            ("hostKeys", Group::HostKey),
            ("savedServers", Group::SavedServer),
            ("print", Group::Print),
        ];
        let mut named: Vec<&str> = by_key.iter().map(|(k, _)| *k).collect();
        named.sort_unstable();
        assert_eq!(keys, named, "a field with no group, or a group named for no field");
        let mut groups: Vec<Group> = by_key.iter().map(|(_, g)| *g).collect();
        groups.sort();
        let mut every = Group::ALL.to_vec();
        every.sort();
        assert_eq!(groups, every, "every group holds one field");
        // each group, one at a time, through every walk over the fields
        let requested = all.clone();
        for (key, group) in by_key {
            let asked = requested.requests().into_iter().find(|r| r.group == group);
            let asked = asked.unwrap_or_else(|| panic!("{key}: `requests` lists it"));
            let one = Permissions::default().with(&asked, &requested);
            assert!(!one.is_empty(), "{group:?}: `with` grants it");
            let rs = one.requests();
            assert!(!rs.is_empty() && rs.iter().all(|r| r.group == group), "{group:?}: {rs:?}");
            assert!(one.holds(&Request::group(group)), "{group:?}: holds");
            assert!(one.more_than(&Permissions::default()).is_some_and(|r| r.group == group), "{group:?}: a command's grant of it is more");
            assert_eq!(one.more_than(&one), None, "{group:?}: and not more than itself");
            assert_eq!(one.intersect(&requested), one, "{group:?}: kept while asked for");
            assert!(one.without(&Request::group(group)).is_empty(), "{group:?}: `without` takes it away");
            assert!(requested.asks_for(&rs[0]), "{group:?}: the manifest side asks for it");
        }
        assert_eq!(all.requests().len(), 10 + 1 + 1 + 1 + 1 + 1 + 1 + 1, "every value of `all` is one request");
        assert!(!all.is_empty() && Permissions::default().is_empty());
        assert_eq!(all.more_than(&all), None);
    }

    /// `Group::ALL` lists every variant once, `name()` is the camelCase serde writes, and `parse`
    /// reads it back: a variant added to the enum is added here by the exhaustive match, or the
    /// test doesn't compile.
    #[test]
    fn the_group_list_is_complete_and_its_names_agree_with_serde() {
        fn ordinal(g: Group) -> usize {
            match g {
                Group::Catalog => 0,
                Group::MetadataWrite => 1,
                Group::LibraryAdd => 2,
                Group::LibraryRemove => 3,
                Group::LibraryImport => 4,
                Group::Pixels => 5,
                Group::Crop => 6,
                Group::VirtualCopy => 7,
                Group::Secrets => 8,
                Group::Network => 9,
                Group::Fs => 10,
                Group::Programs => 11,
                Group::Certificate => 12,
                Group::Sftp => 13,
                Group::HostKey => 14,
                Group::Print => 15,
                Group::SavedServer => 16,
            }
        }
        const VARIANTS: usize = 17;
        let mut seen = [false; VARIANTS];
        for g in Group::ALL {
            let i = ordinal(g);
            assert!(!seen[i], "{g:?} twice");
            seen[i] = true;
            assert_eq!(serde_json::to_value(g).unwrap(), serde_json::Value::String(g.name().into()), "{g:?}: the manifest name and serde's differ");
            assert_eq!(Group::parse(g.name()), Some(g));
        }
        assert!(seen.iter().all(|s| *s), "a variant missing from Group::ALL: {seen:?}");
        assert_eq!(Group::parse("nope"), None);
        assert_eq!(Group::parse("Catalog"), None, "names are case-sensitive");
    }

    #[test]
    fn saved_server_names_are_limited_to_128_characters() {
        assert_eq!(saved_server_value(&"x".repeat(128)).map(|v| v.len()), Some(128));
        assert_eq!(saved_server_value(&"x".repeat(129)), None);
        assert_eq!(saved_server_value(&"\u{e9}".repeat(128)).map(|v| v.chars().count()), Some(128), "characters, not bytes");
        assert_eq!(saved_server_value(&"\u{e9}".repeat(129)), None);
        assert_eq!(saved_server_value("  Box  "), Some("box".into()));
        assert_eq!(saved_server_value(""), None);
        assert_eq!(saved_server_value("   "), None);
        assert_eq!(saved_server_value("a\tb"), None, "a control character");
    }

    #[test]
    fn host_key_values_pin_their_length_port_and_padding() {
        let b64 = |n: usize| "x".repeat(n);
        let at = |tail: &str| host_key_value(&format!("nas.local{tail}"));
        assert!(at(&format!(" SHA256:{}", b64(43))).is_some());
        assert!(at(&format!(" SHA256:{}", b64(42))).is_none(), "one short");
        assert!(at(&format!(" SHA256:{}", b64(44))).is_none(), "one long");
        assert_eq!(at(&format!(" SHA256:{}=", b64(43))).map(|k| k.2), Some(format!("SHA256:{}", b64(43))), "padding dropped");
        assert_eq!(at(&format!(" SHA256:{}==", b64(43))).map(|k| k.2), Some(format!("SHA256:{}", b64(43))));
        assert_eq!(at(&format!(":65535 SHA256:{}", b64(43))).map(|k| k.1), Some(65535));
        assert_eq!(at(&format!(":1 SHA256:{}", b64(43))).map(|k| k.1), Some(1));
        assert!(at(&format!(":0 SHA256:{}", b64(43))).is_none());
        assert!(at(&format!(":65536 SHA256:{}", b64(43))).is_none());
    }

    /// A path a call names is refused when it is longer than any real one, before anything walks
    /// it, and says so without echoing it; a long path under the limit is checked as usual.
    #[test]
    fn an_over_long_path_is_refused_before_it_is_walked() {
        let base = std::env::temp_dir().join(format!("lcc-plugins-longpath-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let p = Permissions { fs: vec![FsRoot { path: base.display().to_string(), write: true }], ..Default::default() };
        let root = base.display().to_string();
        let long = |bytes: usize| format!("{root}/{}", "a".repeat(bytes.saturating_sub(root.len() + 1)));
        // at the limit: walked, and (a single name this long can't exist) inside the root as far as the check goes
        let at = long(MAX_CALL_PATH_BYTES);
        assert_eq!(at.len(), MAX_CALL_PATH_BYTES);
        assert!(p.check_path(&at, false, &[]).is_ok(), "at the limit");
        let over = long(MAX_CALL_PATH_BYTES + 1);
        let e = p.check_path(&over, false, &[]).unwrap_err();
        assert!(e.contains(&over.len().to_string()) && e.contains(&MAX_CALL_PATH_BYTES.to_string()), "{e}");
        assert!(e.len() < 400, "the path is not echoed: {} bytes", e.len());
        // a 16 MiB path: refused at once
        let huge = format!("{root}/{}", "a/".repeat(8 << 20));
        let t = std::time::Instant::now();
        assert!(p.check_path(&huge, true, &[]).is_err());
        assert!(t.elapsed() < std::time::Duration::from_secs(1), "{:?}", t.elapsed());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A disk where the first `n` components of any path exist, found under /real; counts its looks.
    fn disk(n: usize, looks: &std::cell::Cell<usize>) -> impl FnMut(&Path) -> Option<PathBuf> + '_ {
        move |q: &Path| {
            looks.set(looks.get() + 1);
            (q.components().count() <= n).then(|| PathBuf::from("/real").join(q.strip_prefix("/").unwrap_or(q)))
        }
    }

    /// The look at the disk is one per bisection step, not one per component: a path of 10,000
    /// components under the limit costs about `log2(n)` looks, and resolves as before.
    #[test]
    fn resolving_a_many_component_path_looks_at_the_disk_a_few_times() {
        use std::cell::Cell;
        let deep = format!("/exists/here/{}", "d/".repeat(10_000));
        assert!(deep.len() <= MAX_CALL_PATH_BYTES);
        let looks = Cell::new(0);
        let out = resolve_with(Path::new(&deep), disk(5_003, &looks));
        // the first 5,003 components (`/`, exists, here, 5,000 d) canonicalised, the other 5,000 kept
        assert_eq!(out, PathBuf::from("/real").join(deep.trim_start_matches('/')));
        assert!(looks.get() <= 20, "{} looks for 10,003 components", looks.get());
        // nothing exists: handed back as it is
        let looks = Cell::new(0);
        assert_eq!(resolve_with(Path::new("/nothing/at/all"), disk(0, &looks)), PathBuf::from("/nothing/at/all"));
        assert!(looks.get() <= 4, "{}", looks.get());
        // everything exists: one look
        let looks = Cell::new(0);
        assert_eq!(resolve_with(Path::new("/exists/here/a/b"), disk(99, &looks)), PathBuf::from("/real/exists/here/a/b"));
        assert_eq!(looks.get(), 1);
        // the longest existing prefix of an absolute path, the rest appended as it is
        let looks = Cell::new(0);
        assert_eq!(resolve_with(Path::new("/exists/here/new/x"), disk(3, &looks)), PathBuf::from("/real/exists/here/new/x"));
        // a relative or empty path that doesn't exist
        assert_eq!(resolve_with(Path::new(""), |_| None), PathBuf::new());
        assert_eq!(resolve_with(Path::new("rel/x"), |_| None), PathBuf::from("rel/x"));
        // over the limit: no look at all
        let looks = Cell::new(0);
        let big = PathBuf::from(format!("/{}", "a".repeat(MAX_CALL_PATH_BYTES)));
        assert_eq!(resolve_with(&big, disk(99, &looks)), big);
        assert_eq!(looks.get(), 0);
    }

    /// A grant file edited by hand to name a root that isn't a path holds nothing (`""` would be
    /// a prefix of every path).
    #[test]
    fn a_root_that_is_not_an_absolute_path_holds_nothing() {
        let base = std::env::temp_dir().join(format!("lcc-plugins-badroot-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let inside = base.join("a.txt").display().to_string();
        for bad in ["", "rel", "."] {
            let p = Permissions { fs: vec![FsRoot { path: bad.into(), write: true }], ..Default::default() };
            assert!(p.check_path(&inside, false, &[]).is_err(), "{bad:?}");
            assert!(p.check_path(&inside, true, &[]).is_err(), "{bad:?}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A revoked host takes the certificates and host keys the user trusted for it along.
    #[test]
    fn what_a_revoked_host_leaves_behind_is_dropped() {
        let key = format!("SHA256:{}", "A".repeat(43));
        let grant = Permissions {
            network: vec!["a.example.com".into(), "b.example.com".into()],
            sftp: vec!["f.example.com".into(), "g.example.com".into()],
            certificates: vec![cert_key("a.example.com", &"ab".repeat(32)).unwrap(), cert_key("b.example.com", &"cd".repeat(32)).unwrap()],
            host_keys: vec![host_key_key("f.example.com", 22, &key).unwrap(), host_key_key("g.example.com", 22, &key).unwrap()],
            ..Default::default()
        };
        let none = Permissions::default();
        let g = grant.without(&Request::value(Group::Network, "a.example.com")).without_unreachable(&none);
        assert_eq!(g.certificates, vec![cert_key("b.example.com", &"cd".repeat(32)).unwrap()]);
        assert_eq!(g.host_keys.len(), 2, "the other kind is untouched");
        let g = grant.without(&Request::value(Group::Sftp, "g.example.com")).without_unreachable(&none);
        assert_eq!(g.host_keys, vec![host_key_key("f.example.com", 22, &key).unwrap()]);
        assert_eq!(g.certificates.len(), 2);
        // a host the user chose in its settings still reaches
        let chosen = Permissions { network: vec!["a.example.com".into()], ..Default::default() };
        let g = grant.without(&Request::value(Group::Network, "a.example.com")).without_unreachable(&chosen);
        assert_eq!(g.certificates.len(), 2);
        // everything revoked
        assert!(grant.without(&Request::group(Group::Network)).without(&Request::group(Group::Sftp)).without_unreachable(&none).is_empty());
    }
}
