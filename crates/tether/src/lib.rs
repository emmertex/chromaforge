#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub mod link;
pub mod ptp;

#[cfg(test)]
mod tests;

pub const FILE: &str = "tether.json";
pub const SESSION_TOKEN: &str = "{session}";
pub const MAX_LISTING: usize = 100_000;
const MAX_TAKEN: usize = 1_000_000;
const MAX_VOUCHED: usize = 10_000;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct StudioSession {
    pub name: String,
    pub folder: String,
    pub copy: bool,
    pub preset: Option<String>,
    pub metadata_preset: Option<String>,
    pub keywords: Vec<String>,
    pub naming: Option<String>,
    pub collection: Option<String>,
    pub next_seq: usize,
    pub active: bool,
    pub newest: Option<u64>,
    pub shots: usize,
    pub same_as_previous: bool,
    taken: BTreeSet<String>,
    /// Shots the camera link wrote itself (complete the moment they appear: written under a
    /// hidden name, then renamed): they don't wait for [`lcc_watch::QUIET`]. Dropped once taken.
    vouched: BTreeSet<String>,
    /// Shots seen but not yet settled ([`lcc_watch`]); an older session file's `seen` is ignored.
    settle: lcc_watch::Settle<String>,
}

pub(crate) fn write_atomic(path: &Path, body: &[u8], write: &mut dyn FnMut(&mut std::fs::File, &[u8]) -> std::io::Result<()>) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    let r = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        write(&mut f, body)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    r.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

pub fn safe_session_name(s: &str) -> String {
    let n: String = s.trim().chars().map(|c| if matches!(c, '/' | '\\' | ':' | '\0' | '{' | '}') || c.is_control() { '_' } else { c }).collect();
    let n = n.trim().trim_matches('.').trim().to_string();
    if n.is_empty() { "Session".into() } else { n }
}

/// A folder's files: path, and the size and modification time the shared watched-folder rule
/// ([`lcc_watch`]) settles them by.
pub type Listing = Vec<(String, lcc_watch::Sig)>;

/// The regular files of `folder` (links followed) whose names don't start with `.`, sorted.
pub fn list_folder(folder: &Path) -> Result<Listing, String> {
    list_folder_with(folder, |_| false)
}

/// [`list_folder`] that also leaves out the entries `hidden` says are (the engine passes the
/// operating system's own notion, so a hidden file is left out here as in Auto Import).
pub fn list_folder_with(folder: &Path, hidden: impl Fn(&std::fs::DirEntry) -> bool) -> Result<Listing, String> {
    let rd = std::fs::read_dir(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut out: Listing = rd
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.') && !hidden(e))
        .filter_map(|e| {
            let m = std::fs::metadata(e.path()).ok()?;
            m.is_file().then(|| (e.path().to_string_lossy().to_string(), lcc_watch::Sig::new(m.len(), m.modified().ok())))
        })
        .take(MAX_LISTING)
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

impl StudioSession {
    pub fn new(name: &str, folder: &str) -> StudioSession {
        StudioSession { name: safe_session_name(name), folder: folder.trim().to_string(), next_seq: 1, active: true, ..Default::default() }
    }

    pub fn load(dir: &Path) -> Result<Option<StudioSession>, String> {
        let path = dir.join(FILE);
        match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice::<Option<StudioSession>>(&b).map_err(|e| format!("{} is damaged: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn save(session: Option<&StudioSession>, dir: &Path) -> Result<(), String> {
        let path = dir.join(FILE);
        let body = serde_json::to_vec_pretty(&session).map_err(|e| e.to_string())?;
        write_atomic(&path, &body, &mut |f, b| std::io::Write::write_all(f, b))
    }

    /// The shots of `listing` that settled since the last look and weren't taken yet (the shared
    /// watched-folder rule, [`lcc_watch`]: unchanged across two looks and left alone for
    /// [`lcc_watch::QUIET`]); they are taken now.
    pub fn fresh(&mut self, listing: &[(String, lcc_watch::Sig)]) -> Vec<String> {
        self.fresh_at(listing, std::time::SystemTime::now())
    }

    /// [`StudioSession::fresh`] as of `now` (the clock the shots' modification times are held against).
    pub fn fresh_at(&mut self, listing: &[(String, lcc_watch::Sig)], now: std::time::SystemTime) -> Vec<String> {
        let candidates = listing.iter().take(MAX_LISTING).filter(|(p, _)| !self.taken.contains(p)).map(|(p, sig)| {
            // a shot the link wrote is complete: its time is not waited for
            let sig = if self.vouched.contains(p) { lcc_watch::Sig::sized(sig.size) } else { *sig };
            (p.clone(), sig)
        });
        let out: Vec<String> = self.settle.look_at(candidates, now).into_iter().map(|(p, _)| p).collect();
        for p in &out {
            self.vouched.remove(p);
        }
        if self.taken.len().saturating_add(out.len()) <= MAX_TAKEN {
            self.taken.extend(out.iter().cloned());
        }
        out
    }

    /// Shots the camera link just wrote into the folder (complete: they need not be left alone
    /// for [`lcc_watch::QUIET`] first; two scans that agree on their size take them).
    pub fn vouch(&mut self, paths: &[String]) {
        for p in paths {
            if self.vouched.len() < MAX_VOUCHED {
                self.vouched.insert(p.clone());
            }
        }
    }

    /// Shots [`StudioSession::fresh`] handed out whose import didn't run (it failed as a whole):
    /// they are offered again once they settle again, instead of being lost to the session.
    pub fn retry(&mut self, paths: &[String]) {
        for p in paths {
            self.taken.remove(p);
            self.settle.forget(p);
        }
    }

    pub fn skip_existing(&mut self, listing: &[(String, lcc_watch::Sig)]) {
        for (p, _) in listing.iter().take(MAX_LISTING) {
            if self.taken.len() < MAX_TAKEN {
                self.taken.insert(p.clone());
            }
        }
    }

    pub fn taken(&self) -> usize {
        self.taken.len()
    }

    pub fn naming_template(&self) -> Option<String> {
        let t = self.naming.as_deref().map(str::trim).filter(|t| !t.is_empty())?;
        Some(t.replace(SESSION_TOKEN, &safe_session_name(&self.name)))
    }

    pub fn import_params(&self, paths: &[String], destination: Option<&Path>) -> Value {
        let mut p = json!({"paths": paths, "mode": if self.copy { "copy" } else { "add" }});
        if self.copy {
            if let Some(d) = destination {
                p["destination"] = json!(d.join(safe_session_name(&self.name)).to_string_lossy());
                p["organize"] = json!("flat");
            }
            if let Some(t) = self.naming_template() {
                p["rename"] = json!(t);
                p["renameStart"] = json!(self.next_seq.max(1));
            }
        }
        if let Some(x) = &self.preset {
            p["preset"] = json!(x);
        }
        if let Some(x) = &self.metadata_preset {
            p["metadataPreset"] = json!(x);
        }
        if !self.keywords.is_empty() {
            p["keywords"] = json!(self.keywords);
        }
        if let Some(c) = &self.collection {
            p["albumName"] = json!(c);
        }
        p
    }

    pub fn imported(&mut self, imported: &[u64]) {
        if let Some(last) = imported.last() {
            self.newest = Some(*last);
        }
        self.shots = self.shots.saturating_add(imported.len());
        self.next_seq = self.next_seq.max(1).saturating_add(imported.len());
    }

    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "folder": self.folder,
            "copy": self.copy,
            "preset": self.preset,
            "metadataPreset": self.metadata_preset,
            "keywords": self.keywords,
            "naming": self.naming,
            "collection": self.collection,
            "nextSeq": self.next_seq,
            "active": self.active,
            "newest": self.newest,
            "shots": self.shots,
            "sameAsPrevious": self.same_as_previous,
        })
    }
}
