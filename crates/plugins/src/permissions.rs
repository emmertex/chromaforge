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
    /// these. Only in a grant: the user trusts one when a call meets it ([`Group::Certificate`]);
    /// a manifest can't ask for one. Kept while the host is one the manifest may reach.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub certificates: Vec<String>,
}

/// A trusted certificate's value, `"<host> <fingerprint>"`, checked and normalized: a lower-case
/// host name (no wildcard) and the SHA-256 fingerprint of the server's certificate as 32
/// upper-case hex pairs joined by colons (colons and case optional in `v`). → `(host,
/// fingerprint)`; `None` for anything else.
pub fn cert_value(v: &str) -> Option<(String, String)> {
    let (host, fp) = v.trim().split_once(' ')?;
    let host = host.to_ascii_lowercase();
    if host.starts_with("*.") || !valid_host_pattern(&host) {
        return None;
    }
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
        if self.fs.len() > MAX_ROOTS {
            return Err(format!("at most {MAX_ROOTS} filesystem roots"));
        }
        if let Some(r) = self.fs.iter().find(|r| !Path::new(&r.path).is_absolute() || has_parent_refs(Path::new(&r.path))) {
            return Err(format!("filesystem root {:?} must be an absolute path without `..`", r.path));
        }
        if !self.certificates.is_empty() {
            return Err("`certificates` can't be asked for: the user trusts a server's certificate when a request meets it".into());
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
            certificates: self.certificates.iter().filter(|c| cert_value(c).is_some_and(|(host, _)| other.allows_host(&host))).cloned().collect(),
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
    }

    /// The certificate fingerprints trusted for `host` (upper-case colon form).
    pub fn certificates_for(&self, host: &str) -> Vec<String> {
        let host = host.to_ascii_lowercase();
        self.certificates.iter().filter_map(|c| cert_value(c)).filter(|(h, _)| *h == host).map(|(_, f)| f).collect()
    }

    /// Whether the user may be asked to allow `r` of a plug-in whose manifest asks for this set:
    /// one of its requests ([`Permissions::holds`], with a value for the groups that take one), or
    /// a certificate ([`cert_value`]) of a host it may reach.
    pub fn asks_for(&self, r: &Request) -> bool {
        match (r.group, r.value.as_deref()) {
            (Group::Certificate, Some(v)) => cert_value(v).is_some_and(|(host, _)| self.allows_host(&host)),
            (Group::Certificate, None) => false,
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
        let host = host.to_ascii_lowercase();
        self.network.iter().any(|p| match p.strip_prefix("*.") {
            Some(domain) => host.strip_suffix(domain).is_some_and(|rest| rest.len() > 1 && rest.ends_with('.')),
            None => *p == host,
        })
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
        let p = Path::new(path);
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
}

impl Group {
    /// Every group, in the order the Plug-in Manager lists them.
    pub const ALL: [Group; 13] = [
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
        }
    }

    /// The group named `name` (as [`Group::name`] gives it).
    pub fn parse(name: &str) -> Option<Group> {
        Group::ALL.into_iter().find(|g| g.name() == name)
    }

    /// Whether its requests name a value (a host, a folder, a program).
    pub fn has_values(self) -> bool {
        matches!(self, Group::Network | Group::Fs | Group::Programs | Group::Certificate)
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
        ];
        let mut out: Vec<Request> = flags.into_iter().filter(|(on, _)| *on).map(|(_, g)| Request::group(g)).collect();
        out.extend(self.network.iter().map(|h| Request::value(Group::Network, h.clone())));
        out.extend(self.fs.iter().map(|r| Request::value(Group::Fs, r.path.clone())));
        out.extend(self.programs.iter().map(|p| Request::value(Group::Programs, p.id.clone())));
        out.extend(self.certificates.iter().map(|c| Request::value(Group::Certificate, c.clone())));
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
            Group::Network => v.map_or(!self.network.is_empty(), |v| self.network.iter().any(|h| h == v)),
            Group::Fs => v.map_or(!self.fs.is_empty(), |v| self.fs.iter().any(|f| f.path == v)),
            Group::Programs => v.map_or(!self.programs.is_empty(), |v| self.programs.iter().any(|p| p.id == v)),
            Group::Certificate => match v {
                None => !self.certificates.is_empty(),
                Some(v) => cert_value(v).is_some_and(|c| self.certificates.iter().any(|h| cert_value(h).as_ref() == Some(&c))),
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
            Group::Network => out.network.extend(requested.network.iter().filter(|h| v.is_none_or(|v| *h == v)).cloned()),
            Group::Fs => out.fs.extend(requested.fs.iter().filter(|f| v.is_none_or(|v| f.path == v)).cloned()),
            Group::Programs => out.programs.extend(requested.programs.iter().filter(|p| v.is_none_or(|v| p.id == v)).cloned()),
            // the user's trust in one server's certificate, for a host the manifest may reach
            Group::Certificate => {
                if let Some((host, fp)) = v.and_then(cert_value).filter(|(host, _)| requested.allows_host(host)) {
                    out.certificates.push(format!("{host} {fp}"));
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
        self.certificates
            .iter()
            .find(|c| !granted.holds(&Request::value(Group::Certificate, (*c).clone())))
            .map(|c| Request::value(Group::Certificate, c.clone()))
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
        let req =
            Permissions { catalog: true, network: vec!["a.com".into()], fs: vec![FsRoot { path: "/x".into(), write: true }], ..Default::default() };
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
        };
        let e = grant.intersect(&req);
        assert!(e.catalog && !e.metadata_write && !e.library_add && !e.library_import && !e.pixels && !e.crop && !e.virtual_copy && !e.secrets);
        assert_eq!(e.network, vec!["a.com".to_string()]);
        assert_eq!(e.fs, vec![FsRoot { path: "/x".into(), write: false }]);
        // a certificate stays only for a host the request may reach
        assert_eq!(e.certificates.len(), 1);
        assert!(e.certificates[0].starts_with("a.com "));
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
