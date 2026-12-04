//! Capabilities: what a plug-in asks for (in its manifest) and what the user granted.
//!
//! A plug-in gets nothing by default. The effective set for a call is the grant intersected with
//! the request ([`Permissions::intersect`]), so a grant can never widen what the manifest asked
//! for, and revoking a capability takes effect on the next call.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::programs::ProgramDecl;

/// Most network hosts / filesystem roots one plug-in may name.
pub const MAX_HOSTS: usize = 32;
pub const MAX_ROOTS: usize = 16;

/// A capability set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Permissions {
    /// Read the catalog (`catalog.query`, `photo.inspect`, `catalog.stats`, `keyword.list`).
    #[serde(default)]
    pub catalog: bool,
    /// Write standard metadata fields (title, caption, keywords, …) of photos.
    #[serde(default)]
    pub metadata_write: bool,
    /// Add files to the library (`library.add`): a tool's output, from the folder of the photo it
    /// was made from, stacked on it or put in an album that holds it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub library_add: bool,
    /// Remove photos from the library (`library.remove`): soft-delete into Recently Deleted.
    /// The files on disk are never touched.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub library_remove: bool,
    /// Import files into the library (`library.import`): files or folders the plug-in may read,
    /// added, copied or moved as the user's own imports are. The plug-in's own import hooks are
    /// not asked about them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub library_import: bool,
    /// Read a downsized copy of a photo's pixels (`photo.pixels`): the whole uncropped frame, as
    /// the crop tool shows it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pixels: bool,
    /// Set a photo's crop (`develop.setCrop`): one History step per photo, editable afterwards in
    /// the crop tool like any crop.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub crop: bool,
    /// Make a virtual copy of a photo (`photo.virtualCopy`): a new catalog entry sharing the
    /// photo's file, with its own settings, stacked with it. One History step.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub virtual_copy: bool,
    /// Read and keep the plug-in's own secrets (`secrets.get`, `secrets.set`, `secrets.delete`):
    /// API keys, passwords and tokens in the app's secret store (the system keychain or the
    /// encrypted credentials file), never in its settings file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secrets: bool,
    /// Hosts the plug-in may send HTTP(S) requests to: `api.example.com`, or `*.example.com` for
    /// any sub-domain (not the bare domain).
    #[serde(default)]
    pub network: Vec<String>,
    /// Folders the plug-in may read (and, with `write`, write) below.
    #[serde(default)]
    pub fs: Vec<FsRoot>,
    /// Programs the plug-in may start (`program.start`). Granted only by the user, in the Plugin
    /// Manager ([`crate::Manager::set_grant_by_user`]); never through a command.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub programs: Vec<ProgramDecl>,
    /// Server certificates the user trusted for `http.request` (host feature `httpFiles`), each
    /// `"<host> <SHA-256 fingerprint>"` ([`cert_value`]): a server whose certificate no public
    /// authority vouches for (a self-signed home server) is reached when its certificate is one of
    /// these; an `ipps://` printer's too (`print.*`). Only in a grant: the user trusts one when a
    /// call meets it ([`Group::Certificate`]); a manifest can't ask for one. Kept while the host is
    /// one the manifest may reach ([`Permissions::may_trust_certificate`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub certificates: Vec<String>,
    /// Hosts the plug-in may reach over SFTP (`sftp.*`, host feature `sftp`): `files.example.com`,
    /// or `*.example.com` for any sub-domain (not the bare domain), as `network` names them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sftp: Vec<String>,
    /// SSH host keys the user trusted for `sftp.*`, each `"<host>:<port> SHA256:<base64>"`
    /// ([`host_key_value`]): a server is logged in to only when its key is one of these (or the
    /// one pinned for a saved upload server). Only in a grant: the user trusts one when a call
    /// meets it ([`Group::HostKey`]); a manifest can't ask for one. Kept while the host is one the
    /// manifest may reach over SFTP.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_keys: Vec<String>,
    /// Upload servers the user saved (`web.saveServer`) that the plug-in may log in to with their
    /// saved password or key (`sftp.*` naming the server), each by its name, lower-case
    /// ([`saved_server_value`]). Only in a grant: the user lends one when a call meets it
    /// ([`Group::SavedServer`]); a manifest can't ask for one. Kept while the manifest asks for
    /// `sftp` hosts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub saved_servers: Vec<String>,
    /// Send ready-made PDF and JPEG files to IPP printers on the local network (or on a host in
    /// `network`) and ask them about themselves and their jobs (`print.*`, host feature `print`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub print: bool,
}

/// Whether `host` (lower-case, an IPv6 address without brackets) is on the local network, where a
/// printer may be reached with the `print` permission alone: `localhost`, a `.local` (mDNS),
/// `.home.arpa` or `.lan` name, or a loopback, private or link-local address (IPv4 10/8,
/// 172.16/12, 192.168/16, 169.254/16; IPv6 ::1, fc00::/7, fe80::/10). A name without dots is not
/// (the resolver's search domains may take it anywhere), and neither is any other way of writing
/// an IPv4 address that the system resolver reads as one (`0x7f000001`, `010.1`).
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
    if inet_aton(&h).is_some() {
        return false;
    }
    let name_ok = !h.is_empty() && h.len() <= 253 && h.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.');
    // a name of digits and dots that isn't an address is not a local name
    name_ok
        && !h.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && (h == "localhost" || [".localhost", ".local", ".home.arpa", ".lan"].iter().any(|s| h.ends_with(s)))
}

/// `h` as the C library's `inet_aton` (which `getaddrinfo` falls back to) reads an IPv4 address:
/// 1-4 parts split by dots, each decimal, octal (a leading `0`) or hex (`0x`), the last filling
/// the bytes the others leave. None when it isn't one.
fn inet_aton(h: &str) -> Option<std::net::Ipv4Addr> {
    let parts: Vec<&str> = h.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut nums: Vec<u64> = Vec::with_capacity(parts.len());
    for p in &parts {
        let n = if let Some(x) = p.strip_prefix("0x") {
            if x.is_empty() { 0 } else { u64::from_str_radix(x, 16).ok()? }
        } else if p.len() > 1 && p.starts_with('0') {
            u64::from_str_radix(p.get(1..)?, 8).ok()?
        } else {
            p.parse::<u64>().ok()?
        };
        nums.push(n);
    }
    let (last, head) = nums.split_last()?;
    if head.iter().any(|n| *n > 255) {
        return None;
    }
    // the last part fills the bytes the others leave: 4 bytes after none, 1 after three
    let room = 4usize.saturating_sub(head.len());
    if *last > (u64::MAX >> (64 - 8 * room as u32)) {
        return None;
    }
    let mut v: u64 = *last;
    for (i, n) in head.iter().enumerate() {
        v |= n << (24 - 8 * i as u32);
    }
    u32::try_from(v).ok().map(std::net::Ipv4Addr::from)
}

/// A host as grants keep it for certificates: lower-case, an IPv6 address (no brackets) in its
/// shortest form. None when it is neither a host name nor an IP address.
fn cert_host(host: &str) -> Option<String> {
    let host = host.trim().to_ascii_lowercase();
    if let Ok(ip) = host.parse::<std::net::Ipv6Addr>() {
        return Some(ip.to_string());
    }
    (!host.starts_with("*.") && valid_host_pattern(&host)).then_some(host)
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
        Some(domain) => host.strip_suffix(domain).is_some_and(|rest| rest.len() > 1 && rest.ends_with('.')),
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

fn valid_host_pattern(h: &str) -> bool {
    let h = h.strip_prefix("*.").unwrap_or(h);
    !h.is_empty()
        && h.len() <= 253
        && h.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        && !h.starts_with('.')
        && !h.ends_with('.')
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
        !self.catalog
            && !self.metadata_write
            && !self.library_add
            && !self.library_remove
            && !self.library_import
            && !self.pixels
            && !self.crop
            && !self.virtual_copy
            && !self.secrets
            && self.network.is_empty()
            && self.fs.is_empty()
            && self.programs.is_empty()
            && self.certificates.is_empty()
            && self.sftp.is_empty()
            && self.host_keys.is_empty()
            && self.saved_servers.is_empty()
            && !self.print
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
            if real.starts_with(resolve(Path::new(&root.path))) {
                return Ok(real);
            }
        }
        Err(format!("{path}: not inside a folder this plug-in may {}", if write { "write" } else { "read" }))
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

/// One thing a manifest asks for, as the user allows or denies it: a group, and for `network`,
/// `fs` and `programs` the host, folder or program id.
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
        let flags = [
            (self.catalog, Group::Catalog),
            (self.metadata_write, Group::MetadataWrite),
            (self.library_add, Group::LibraryAdd),
            (self.library_remove, Group::LibraryRemove),
            (self.library_import, Group::LibraryImport),
            (self.pixels, Group::Pixels),
            (self.crop, Group::Crop),
            (self.virtual_copy, Group::VirtualCopy),
            (self.secrets, Group::Secrets),
            (self.print, Group::Print),
        ];
        let mut out: Vec<Request> = flags.into_iter().filter(|(on, _)| *on).map(|(_, g)| Request::group(g)).collect();
        out.extend(self.network.iter().map(|h| Request::value(Group::Network, h.clone())));
        out.extend(self.fs.iter().map(|r| Request::value(Group::Fs, r.path.clone())));
        out.extend(self.programs.iter().map(|p| Request::value(Group::Programs, p.id.clone())));
        out.extend(self.certificates.iter().map(|c| Request::value(Group::Certificate, c.clone())));
        out.extend(self.sftp.iter().map(|h| Request::value(Group::Sftp, h.clone())));
        out.extend(self.host_keys.iter().map(|k| Request::value(Group::HostKey, k.clone())));
        out.extend(self.saved_servers.iter().map(|n| Request::value(Group::SavedServer, n.clone())));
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
    /// program with its entry. Nothing changes when `requested` doesn't ask for `r`.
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
        let flags = [
            (self.catalog && !granted.catalog, Group::Catalog),
            (self.metadata_write && !granted.metadata_write, Group::MetadataWrite),
            (self.library_add && !granted.library_add, Group::LibraryAdd),
            (self.library_remove && !granted.library_remove, Group::LibraryRemove),
            (self.library_import && !granted.library_import, Group::LibraryImport),
            (self.pixels && !granted.pixels, Group::Pixels),
            (self.crop && !granted.crop, Group::Crop),
            (self.virtual_copy && !granted.virtual_copy, Group::VirtualCopy),
            (self.secrets && !granted.secrets, Group::Secrets),
            (self.print && !granted.print, Group::Print),
        ];
        if let Some((_, g)) = flags.into_iter().find(|(more, _)| *more) {
            return Some(Request::group(g));
        }
        if let Some(h) = self.network.iter().find(|h| !granted.network.contains(h)) {
            return Some(Request::value(Group::Network, h.clone()));
        }
        if let Some(f) = self.fs.iter().find(|f| !granted.fs.iter().any(|g| g.path == f.path && (g.write || !f.write))) {
            return Some(Request::value(Group::Fs, f.path.clone()));
        }
        if let Some(p) = self.programs.iter().find(|p| !granted.programs.iter().any(|g| p.within(g))) {
            return Some(Request::value(Group::Programs, p.id.clone()));
        }
        if let Some(c) = self.certificates.iter().find(|c| !granted.holds(&Request::value(Group::Certificate, (*c).clone()))) {
            return Some(Request::value(Group::Certificate, c.clone()));
        }
        if let Some(h) = self.sftp.iter().find(|h| !granted.sftp.contains(h)) {
            return Some(Request::value(Group::Sftp, h.clone()));
        }
        if let Some(k) = self.host_keys.iter().find(|k| !granted.holds(&Request::value(Group::HostKey, (*k).clone()))) {
            return Some(Request::value(Group::HostKey, k.clone()));
        }
        self.saved_servers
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

/// `p` with its longest existing prefix canonicalised (symbolic links resolved) and the missing
/// rest appended.
fn resolve(p: &Path) -> PathBuf {
    let mut existing = p.to_path_buf();
    let mut rest = Vec::new();
    // bounded: one step per component
    for _ in 0..4096 {
        if let Ok(c) = existing.canonicalize() {
            let mut out = c;
            for r in rest.iter().rev() {
                out.push(r);
            }
            return out;
        }
        match (existing.file_name().map(|n| n.to_os_string()), existing.parent().map(Path::to_path_buf)) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent;
            }
            _ => break,
        }
    }
    p.to_path_buf()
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
}
