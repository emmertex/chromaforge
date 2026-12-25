//! Per-plug-in metadata namespace (`library id -> photo id -> {key: value}`), isolated from catalog.
//! Legacy flat files (`photo -> {...}`) are preserved and claimed by the first scoped library.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Map, Value};

use crate::{Error, Result};

pub const MAX_NAMESPACE_BYTES: usize = 16 << 20;

type Photos = BTreeMap<String, Map<String, Value>>;

const FORMAT: u64 = 2;
const LEGACY_KEY: &str = "(unclaimed)";

/// The name values set aside are kept under: no library id has a space.
fn aside_scope(library: &str, tag: &str) -> String {
    format!("{library} before-restore {tag}")
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct File {
    format: u64,
    libraries: BTreeMap<String, Photos>,
}

#[derive(Debug, Default)]
pub struct NamespaceStore {
    path: Option<PathBuf>,
    libraries: BTreeMap<String, Photos>,
    legacy: Option<Photos>,
    scope: String,
    dirty: bool,
}

impl NamespaceStore {
    pub fn in_memory() -> NamespaceStore {
        NamespaceStore::default()
    }

    /// Missing = empty; unreadable/corrupt = Err (never silently overwritten).
    pub fn open(path: PathBuf) -> Result<NamespaceStore> {
        let bad = |e: String| Error::Io(format!("{}: {e}", path.display()));
        let mut store = NamespaceStore { path: Some(path.clone()), ..NamespaceStore::default() };
        match lcc_readcap::read(&path, MAX_NAMESPACE_BYTES as u64) {
            Err(lcc_readcap::ReadError::TooLarge(_)) => return Err(bad("too large".into())),
            Ok(b) => {
                let v: Value = serde_json::from_slice(&b).map_err(|e| bad(e.to_string()))?;
                if v.get("format").is_some() {
                    let f: File = serde_json::from_value(v).map_err(|e| bad(e.to_string()))?;
                    if f.format > FORMAT {
                        return Err(bad(format!("written by a newer version (format {})", f.format)));
                    }
                    store.libraries = f.libraries;
                    store.legacy = store.libraries.remove(LEGACY_KEY).filter(|l| !l.is_empty());
                } else {
                    let legacy: Photos = serde_json::from_value(v).map_err(|e| bad(e.to_string()))?;
                    store.legacy = Some(legacy).filter(|l| !l.is_empty());
                }
            }
            Err(lcc_readcap::ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(bad(e.to_string())),
        }
        Ok(store)
    }

    /// Sets active library scope (`""` = unscoped). First non-empty scope claims legacy data; returns whether claimed.
    pub fn set_scope(&mut self, library: &str) -> bool {
        self.scope = library.to_string();
        if library.is_empty() {
            return false;
        }
        let Some(legacy) = self.legacy.take() else { return false };
        let into = self.libraries.entry(library.to_string()).or_default();
        for (photo, fields) in legacy {
            let have = into.entry(photo).or_default();
            for (k, v) in fields {
                have.entry(k).or_insert(v);
            }
        }
        self.dirty = true;
        true
    }

    /// The values of `library`'s photos numbered `from` and up are moved out from under it, kept under `tag`: a restored
    /// catalog gives those numbers to other photos. What is already kept under `tag` is never written over: a photo that has
    /// values there keeps these where they are. → how many photos' values moved. ([`NamespaceStore::bring_back`].)
    pub fn set_aside(&mut self, library: &str, from: u64, tag: &str) -> usize {
        if library.is_empty() {
            return 0;
        }
        let scope = std::mem::take(&mut self.scope);
        // (values from before they were kept per library are this one's, as when it is next used)
        self.set_scope(library);
        self.scope = scope;
        let aside = aside_scope(library, tag);
        let taken: std::collections::BTreeSet<String> = self.libraries.get(&aside).map(|p| p.keys().cloned().collect()).unwrap_or_default();
        let Some(photos) = self.libraries.get_mut(library) else { return 0 };
        let going: Vec<String> = photos.keys().filter(|k| k.parse::<u64>().is_ok_and(|id| id >= from) && !taken.contains(*k)).cloned().collect();
        let moved: Photos = going.iter().filter_map(|k| photos.remove_entry(k)).collect();
        if photos.is_empty() {
            self.libraries.remove(library);
        }
        let n = moved.len();
        if n > 0 {
            self.libraries.entry(aside).or_default().extend(moved);
            self.dirty = true;
        }
        n
    }

    /// Undo [`NamespaceStore::set_aside`]: what was set aside under `tag` is `library`'s again.
    pub fn bring_back(&mut self, library: &str, tag: &str) -> usize {
        let Some(photos) = self.libraries.remove(&aside_scope(library, tag)) else { return 0 };
        let n = photos.len();
        self.libraries.entry(library.to_string()).or_default().extend(photos);
        self.dirty = true;
        n
    }

    fn data(&self) -> Option<&Photos> {
        self.libraries.get(&self.scope)
    }

    pub fn get(&self, photo: &str) -> Value {
        self.data().and_then(|d| d.get(photo)).cloned().map(Value::Object).unwrap_or(Value::Object(Map::new()))
    }

    pub fn set(&mut self, photo: &str, key: &str, value: Value) -> std::result::Result<(), String> {
        if photo.is_empty() || photo.len() > 128 || key.is_empty() || key.len() > 128 {
            return Err("photo and key must be 1-128 bytes".into());
        }
        if value.is_null() {
            if let Some(d) = self.libraries.get_mut(&self.scope) {
                if let Some(m) = d.get_mut(photo) {
                    m.remove(key);
                    if m.is_empty() {
                        d.remove(photo);
                    }
                }
                if d.is_empty() {
                    self.libraries.remove(&self.scope);
                }
            }
        } else {
            let old = self.libraries.entry(self.scope.clone()).or_default().entry(photo.to_string()).or_default().insert(key.to_string(), value);
            if self.serialized().map_or(usize::MAX, |b| b.len()) > MAX_NAMESPACE_BYTES {
                if let Some(m) = self.libraries.get_mut(&self.scope).and_then(|d| d.get_mut(photo)) {
                    match old {
                        Some(o) => m.insert(key.to_string(), o),
                        None => m.remove(key),
                    };
                }
                return Err(format!("namespace would exceed {MAX_NAMESPACE_BYTES} bytes"));
            }
        }
        self.dirty = true;
        Ok(())
    }

    pub fn photos(&self) -> Vec<String> {
        self.data().map(|d| d.keys().cloned().collect()).unwrap_or_default()
    }

    fn serialized(&self) -> serde_json::Result<Vec<u8>> {
        #[derive(serde::Serialize)]
        struct FileRef<'a> {
            format: u64,
            libraries: BTreeMap<&'a str, &'a Photos>,
        }
        match &self.legacy {
            Some(l) if self.libraries.is_empty() => serde_json::to_vec(l),
            legacy => {
                let mut libraries: BTreeMap<&str, &Photos> = self.libraries.iter().map(|(k, v)| (k.as_str(), v)).collect();
                if let Some(l) = legacy {
                    libraries.insert(LEGACY_KEY, l);
                }
                serde_json::to_vec(&FileRef { format: FORMAT, libraries })
            }
        }
    }

    /// Writes the store if it changed (atomically and durably: a synced temporary file renamed over the old one).
    pub fn save(&mut self) -> Result<()> {
        let (Some(path), true) = (&self.path, self.dirty) else { return Ok(()) };
        let bytes = self.serialized().map_err(|e| Error::Io(e.to_string()))?;
        write_atomic(path, &bytes)?;
        self.dirty = false;
        Ok(())
    }
}

pub(crate) fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    let io = |e: std::io::Error| Error::Io(format!("{}: {e}", path.display()));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    // a unique temp file, synced, renamed over the old one, then the folder synced
    crate::safe_io::write_atomic(path, bytes).map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `p.json` in an empty Temp folder of the test's own, removed when the test ends.
    fn tmp(name: &str) -> lcc_testkit::TempFile {
        lcc_testkit::TempFile::new(&format!("lcc-ns-{name}"), "p.json")
    }

    /// The values of ids a restored catalog gives out again move aside, the rest stay, and an undo brings them back.
    #[test]
    fn values_of_reissued_photo_ids_are_set_aside_and_come_back() {
        let path = tmp("aside");
        let mut s = NamespaceStore::open(path.to_path_buf()).unwrap();
        s.set_scope("B");
        s.set("9", "job", json!("b9")).unwrap();
        s.set_scope("A");
        for id in ["3", "4", "5", "not-a-number"] {
            s.set(id, "job", json!(id)).unwrap();
        }
        assert_eq!(s.set_aside("A", 4, "2026-01-01 000000"), 2, "four and five");
        // under the same tag again: what is kept there is not written over, and the value that would have stays put
        s.set_scope("A");
        s.set("4", "job", json!("a later 4")).unwrap();
        s.set("6", "job", json!("6")).unwrap();
        assert_eq!(s.set_aside("A", 4, "2026-01-01 000000"), 1, "six only");
        assert_eq!(s.get("4")["job"], "a later 4");
        assert_eq!(s.set_aside("A", 4, "another time"), 1);
        assert_eq!(s.bring_back("A", "another time"), 1);
        s.set("4", "job", Value::Null).unwrap();
        s.save().unwrap();
        let mut s = NamespaceStore::open(path.to_path_buf()).unwrap();
        s.set_scope("A");
        assert_eq!(s.photos(), vec!["3".to_string(), "not-a-number".to_string()]);
        s.set("4", "job", json!("the new photo's")).unwrap();
        assert_eq!(s.bring_back("A", "another stamp"), 0);
        assert_eq!(s.bring_back("A", "2026-01-01 000000"), 3);
        assert_eq!(s.get("4")["job"], "4");
        assert_eq!(s.get("5")["job"], "5");
        s.set_scope("B");
        assert_eq!(s.get("9")["job"], "b9", "another library's are not touched");
        assert_eq!(s.set_aside("", 0, "x"), 0);
        assert_eq!(s.set_aside("C", 0, "x"), 0, "nothing of its own");
    }

    #[test]
    fn libraries_keep_their_own_values_and_old_files_are_claimed() {
        // libraries keep their own values
        // Photo ids are per library: two libraries' photo 1 keep their own values, also after a reload.
        // (Before, the namespace was keyed by photo id alone and library B saw library A's value.)
        {
            let path = tmp("libs");
            let mut s = NamespaceStore::open(path.to_path_buf()).unwrap();
            s.set_scope("A");
            s.set("1", "job", json!("A-job")).unwrap();
            s.set_scope("B");
            assert_eq!(s.get("1"), json!({}), "library B doesn't see library A's photo 1");
            assert!(s.photos().is_empty());
            s.set("1", "job", json!("B-job")).unwrap();
            s.save().unwrap();
            let mut s = NamespaceStore::open(path.to_path_buf()).unwrap();
            s.set_scope("A");
            assert_eq!(s.get("1")["job"], "A-job");
            s.set_scope("B");
            assert_eq!(s.get("1")["job"], "B-job");
            s.set("1", "job", Value::Null).unwrap();
            assert!(s.photos().is_empty());
            s.set_scope("A");
            assert_eq!(s.photos(), vec!["1".to_string()]);
        }
        // old files are claimed by the first library
        // A file from before is claimed whole by the first library with an id, and not by a session
        // without one; until then it is saved back unchanged next to new data.
        {
            let path = tmp("legacy");
            std::fs::write(&path, br#"{"7":{"job":"old"}}"#).unwrap();
            let mut s = NamespaceStore::open(path.to_path_buf()).unwrap();
            assert!(!s.set_scope(""));
            assert_eq!(s.get("7"), json!({}));
            s.set("8", "job", json!("no library")).unwrap();
            s.save().unwrap();
            let mut s = NamespaceStore::open(path.to_path_buf()).unwrap();
            assert!(s.set_scope("A"), "claimed");
            assert_eq!(s.get("7")["job"], "old");
            s.save().unwrap();
            let mut s = NamespaceStore::open(path.to_path_buf()).unwrap();
            assert!(!s.set_scope("B"), "already claimed");
            assert_eq!(s.get("7"), json!({}));
            s.set_scope("A");
            assert_eq!(s.get("7")["job"], "old");
            s.set_scope("");
            assert_eq!(s.get("8")["job"], "no library");
        }
    }

    #[test]
    fn newer_or_corrupt_files_are_refused() {
        let path = tmp("newer");
        std::fs::write(&path, br#"{"format":99,"libraries":{}}"#).unwrap();
        assert!(NamespaceStore::open(path.to_path_buf()).is_err());
        std::fs::write(&path, br#"{"format":2,"libraries":7}"#).unwrap();
        assert!(NamespaceStore::open(path.to_path_buf()).is_err());
    }
}
