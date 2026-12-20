//! Trained identity prototypes computed from confirmed (**Named**) faces (issue #1886).
//!
//! Training picks *which* of a person's confirmed faces recognition learns from (all of them, a
//! top-of-the-list subset, or a multi-selected subset in People mode) and records the ones it left out;
//! faces confirmed later join at once, so a prototype never freezes a person's identity. The stored
//! centroid is the summary of the trained faces (shown in the UI, and the fallback when their embeddings
//! are gone). Prototypes are tied to the active recognition model's tag and dimension, stored locally
//! beside the library (`face-prototypes-<model id>.json`, never written to XMP or exports), and reloaded
//! when the library or model changes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lcc_geom::Rect;
use serde::{Deserialize, Serialize};

use crate::bounded_read::ReadError;

/// Most person prototypes retained in one file.
const MAX_PEOPLE: usize = 50_000;
/// Most confirmed face samples recorded per person prototype.
pub(crate) const MAX_SAMPLES_PER_PERSON: usize = 10_000;
/// Current JSON format version.
const VERSION: u32 = 1;

/// One confirmed face region included in a person's trained prototype.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct PrototypeSample {
    pub photo: u64,
    pub index: usize,
    pub rect: Rect,
}

/// One person's trained recognition prototype.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PersonPrototype {
    pub name: String,
    pub centroid: Arc<[f32]>,
    /// Number of embedded confirmed faces averaged into `centroid`.
    pub faces: usize,
    /// Number of confirmed faces in the training selection (may exceed `faces` if outliers were
    /// skipped or some faces lacked embeddings).
    pub selected: usize,
    pub samples: Vec<PrototypeSample>,
    /// Confirmed faces the training left out of matching (a per-person cap, or a picked subset). A face named
    /// after training is not here, so it teaches recognition immediately. Kept to [`MAX_SAMPLES_PER_PERSON`] like
    /// `samples`: past that many, the faces beyond the cap are forgotten and count towards matching again.
    pub excluded: Vec<PrototypeSample>,
    /// `YYYY-MM-DD` when this prototype was last trained.
    pub trained_at: String,
}

impl PersonPrototype {
    /// Whether every face this prototype was trained on still carries the person's name with the box it had:
    /// `present` is the person's named faces now, by photo and region index. A renamed, moved or removed face
    /// makes the prototype stale (the caller then matches their faces as the library holds them).
    pub fn is_current(&self, present: &std::collections::HashMap<(u64, usize), Rect>) -> bool {
        self.samples.iter().all(|sample| present.get(&(sample.photo, sample.index)).is_some_and(|rect| *rect == sample.rect))
    }
}

#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    tag: String,
    dim: usize,
    #[serde(default)]
    people: Vec<StoredPerson>,
}

#[derive(Serialize, Deserialize)]
struct StoredPerson {
    name: String,
    centroid: Vec<f32>,
    faces: usize,
    #[serde(default)]
    selected: usize,
    #[serde(default)]
    samples: Vec<PrototypeSample>,
    #[serde(default)]
    excluded: Vec<PrototypeSample>,
    #[serde(default)]
    trained_at: String,
}

/// Canonical person lookup key (case-insensitive, trimmed).
pub(crate) fn person_key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// Model-scoped collection of trained person prototypes, cached beside the library.
#[derive(Default)]
pub(crate) struct Prototypes {
    pub tag: String,
    pub dim: usize,
    pub path: Option<PathBuf>,
    /// Monotonically incremented whenever prototypes change, so suggestion caches invalidate at once.
    pub revision: u64,
    people: HashMap<String, PersonPrototype>,
    /// Why the file at `path` wasn't read; while set it is never written over or removed by a save.
    blocked: Option<String>,
    /// Largest file read or written; `None` for this computer's figure ([`crate::memory::own_file_limit`]).
    limit: Option<u64>,
}

impl Prototypes {
    pub fn len(&self) -> usize {
        self.people.len()
    }

    pub fn is_empty(&self) -> bool {
        self.people.is_empty()
    }

    pub fn total_faces(&self) -> usize {
        self.people.values().map(|p| p.faces).sum()
    }

    pub fn get(&self, key: &str) -> Option<&PersonPrototype> {
        self.people.get(&person_key(key))
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &PersonPrototype)> {
        self.people.iter()
    }

    /// Insert or replace one person's prototype.
    pub fn set(&mut self, mut proto: PersonPrototype) {
        let key = person_key(&proto.name);
        if key.is_empty() || proto.centroid.len() != self.dim || !proto.centroid.iter().all(|v| v.is_finite()) {
            return;
        }
        proto.samples.truncate(MAX_SAMPLES_PER_PERSON);
        // a person with more left-out faces than the cap keeps the first ones only: the rest are forgotten, so they
        // join matching again (10 000 per person, far past what one identity's faces can keep apart)
        proto.excluded.truncate(MAX_SAMPLES_PER_PERSON);
        if self.people.len() >= MAX_PEOPLE && !self.people.contains_key(&key) {
            return;
        }
        self.people.insert(key, proto);
        self.revision = self.revision.wrapping_add(1);
    }

    /// Remove one person's prototype; returns `true` if one existed.
    pub fn remove(&mut self, name: &str) -> bool {
        let removed = self.people.remove(&person_key(name)).is_some();
        if removed {
            self.revision = self.revision.wrapping_add(1);
        }
        removed
    }

    /// Forget all trained prototypes for the current model.
    pub fn clear(&mut self) {
        if !self.people.is_empty() {
            self.people.clear();
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Update prototype keys when a person is renamed (or merged into an existing person).
    /// When merging two people, any stale prototype under the source name is dropped so the
    /// merged identity does not silently keep only one person's old centroid.
    pub fn rename(&mut self, from: &str, to: &str, merged: bool) -> bool {
        let from_key = person_key(from);
        let to_key = person_key(to);
        let to_trimmed = to.trim();
        if from_key.is_empty() || to_key.is_empty() {
            return false;
        }
        if from_key == to_key {
            if let Some(entry) = self.people.get_mut(&from_key)
                && entry.name != to_trimmed
            {
                entry.name = to_trimmed.to_string();
                self.revision = self.revision.wrapping_add(1);
                return true;
            }
            return false;
        }
        let moved = self.people.remove(&from_key);
        if merged {
            // Merging two people changes the identity's confirmed face pool: drop both old
            // prototypes so recognition uses the combined faces until the user retrains.
            let dropped_target = self.people.remove(&to_key).is_some();
            if moved.is_some() || dropped_target {
                self.revision = self.revision.wrapping_add(1);
                return true;
            }
            return false;
        }
        if let Some(mut entry) = moved {
            entry.name = to_trimmed.to_string();
            self.people.insert(to_key, entry);
            self.revision = self.revision.wrapping_add(1);
            return true;
        }
        false
    }

    /// Switch to another model or library, loading any persisted prototypes that match `tag` and `dim`.
    pub fn reset(&mut self, tag: &str, dim: usize, path: Option<PathBuf>) {
        self.tag = tag.to_string();
        self.dim = dim;
        self.path = path;
        self.people.clear();
        self.blocked = None;
        self.revision = self.revision.wrapping_add(1);
        if let Some(p) = self.path.clone() {
            self.load(&p);
        }
    }

    fn load(&mut self, path: &Path) {
        if self.dim == 0 || self.tag.is_empty() {
            return;
        }
        let limit = self.limit();
        let bytes = match crate::bounded_read::read_bounded(path, limit) {
            Ok(bytes) => bytes,
            Err(ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(ReadError::Io(e)) => return self.block(path, &format!("couldn't be read: {e}")),
            Err(ReadError::NotAFile) => return self.block(path, "is not a file"),
            Err(ReadError::TooLarge(len)) => {
                return self.block(path, &format!("is {} MB, more than the {} MB this computer reads", len >> 20, limit >> 20));
            }
        };
        let file = match serde_json::from_slice::<StoredFile>(&bytes) {
            Ok(file) => file,
            Err(e) => return self.block(path, &format!("is damaged: {e}")),
        };
        if file.version != VERSION || file.tag != self.tag || file.dim != self.dim {
            return;
        }
        for person in file.people.into_iter().take(MAX_PEOPLE) {
            let name = person.name.trim();
            if name.is_empty() || name.chars().count() > 200 {
                continue;
            }
            if person.centroid.len() != self.dim || !person.centroid.iter().all(|v| v.is_finite()) {
                continue;
            }
            let norm_sq: f64 = person.centroid.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
            if !norm_sq.is_finite() || norm_sq <= 0.0 {
                continue;
            }
            let samples: Vec<PrototypeSample> = person
                .samples
                .into_iter()
                .take(MAX_SAMPLES_PER_PERSON)
                .filter(|s| [s.rect.x0, s.rect.y0, s.rect.x1, s.rect.y1].iter().all(|v| v.is_finite()))
                .collect();
            let excluded: Vec<PrototypeSample> = person
                .excluded
                .into_iter()
                .take(MAX_SAMPLES_PER_PERSON)
                .filter(|s| [s.rect.x0, s.rect.y0, s.rect.x1, s.rect.y1].iter().all(|v| v.is_finite()))
                .collect();
            let key = person_key(name);
            self.people.insert(
                key,
                PersonPrototype {
                    name: name.to_string(),
                    centroid: person.centroid.into(),
                    faces: person.faces.max(1),
                    selected: person.selected.max(person.faces),
                    samples,
                    excluded,
                    trained_at: person.trained_at,
                },
            );
        }
    }

    /// Why the trained faces on disk weren't read, if they weren't.
    pub fn problem(&self) -> Option<&str> {
        self.blocked.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn refuse_saves_for_test(&mut self, why: &str) {
        self.blocked = Some(why.to_string());
    }

    fn limit(&self) -> u64 {
        self.limit.unwrap_or_else(crate::memory::own_file_limit)
    }

    fn block(&mut self, path: &Path, why: &str) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let message = format!(
            "the trained faces in {name} weren't loaded: the file {why}. It is left as it is; move it out of the library folder to start again"
        );
        log::warn!("{message}");
        self.blocked = Some(message);
    }

    /// Forget all trained prototypes and remove their file, including one that couldn't be read: what the user asked
    /// for when clearing everything.
    pub fn discard(&mut self) -> std::io::Result<()> {
        self.blocked = None;
        self.clear();
        self.save()
    }

    /// Atomically write the prototypes for the active model to disk (or remove the file when empty).
    pub fn save(&self) -> std::io::Result<()> {
        if let Some(why) = &self.blocked {
            return Err(std::io::Error::other(why.clone()));
        }
        let Some(path) = self.path.as_ref() else {
            return Ok(());
        };
        if self.people.is_empty() {
            match std::fs::remove_file(path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        let mut people: Vec<StoredPerson> = self
            .people
            .values()
            .map(|p| StoredPerson {
                name: p.name.clone(),
                centroid: p.centroid.to_vec(),
                faces: p.faces,
                selected: p.selected,
                samples: p.samples.clone(),
                excluded: p.excluded.clone(),
                trained_at: p.trained_at.clone(),
            })
            .collect();
        people.sort_by_cached_key(|a| lcc_catalog::names::name_key(&a.name));
        let file = StoredFile { version: VERSION, tag: self.tag.clone(), dim: self.dim, people };
        let bytes = serde_json::to_vec(&file).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let limit = self.limit();
        if bytes.len() as u64 > limit {
            return Err(std::io::Error::other(format!(
                "the trained faces would take {} MB, more than the {} MB this computer can read back, so the file is left as it was; train fewer faces per person",
                (bytes.len() as u64 >> 20) + 1,
                limit >> 20
            )));
        }
        lcc_catalog::safe_file::write_atomic_nosync(path, &bytes)
    }

    /// Delete every persisted prototype file in a library folder (`face-prototypes-*.json`).
    pub fn remove_files(dir: &Path) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                let name = e.file_name();
                let name = name.to_string_lossy();
                if lcc_catalog::library_files::name_matches(lcc_catalog::library_files::FACE_PROTOTYPES, &name) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(photo: u64, index: usize) -> PrototypeSample {
        PrototypeSample { photo, index, rect: Rect { x0: 0.1, y0: 0.2, x1: 0.3, y1: 0.4 } }
    }

    #[test]
    fn prototypes_roundtrip_and_reject_mismatched_or_corrupt_files() {
        let dir = std::env::temp_dir().join(format!("lc-proto-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("face-prototypes-tiny.json");

        let mut store = Prototypes::default();
        store.reset("tiny@abc", 3, Some(path.clone()));
        store.set(PersonPrototype {
            name: "Alice".into(),
            centroid: vec![1.0, 0.0, 0.0].into(),
            faces: 5,
            selected: 6,
            samples: vec![sample(1, 0), sample(2, 1)],
            excluded: vec![sample(3, 2)],
            trained_at: "2026-12-04".into(),
        });
        store.save().unwrap();

        let mut loaded = Prototypes::default();
        loaded.reset("tiny@abc", 3, Some(path.clone()));
        let alice = loaded.get("alice").expect("case-insensitive lookup");
        assert_eq!(alice.name, "Alice");
        assert_eq!(alice.faces, 5);
        assert_eq!(alice.selected, 6);
        assert_eq!(alice.samples.len(), 2);
        assert_eq!(alice.excluded, vec![sample(3, 2)], "the faces left out of matching survive a restart");
        // and a face still where the training left it keeps the prototype current, while a moved one does not
        let here = HashMap::from([((1, 0), Rect { x0: 0.1, y0: 0.2, x1: 0.3, y1: 0.4 }), ((2, 1), Rect { x0: 0.1, y0: 0.2, x1: 0.3, y1: 0.4 })]);
        assert!(alice.is_current(&here));
        let moved = HashMap::from([((1, 0), Rect { x0: 0.5, y0: 0.2, x1: 0.7, y1: 0.4 })]);
        assert!(!alice.is_current(&moved));

        // Wrong model tag or wrong dimension ignores the file cleanly.
        let mut wrong_tag = Prototypes::default();
        wrong_tag.reset("other@xyz", 3, Some(path.clone()));
        assert!(wrong_tag.is_empty());
        let mut wrong_dim = Prototypes::default();
        wrong_dim.reset("tiny@abc", 64, Some(path.clone()));
        assert!(wrong_dim.is_empty());

        // Corrupt JSON or NaN/zero vectors never panic.
        std::fs::write(&path, b"{not json").unwrap();
        let mut corrupt = Prototypes::default();
        corrupt.reset("tiny@abc", 3, Some(path.clone()));
        assert!(corrupt.is_empty());

        std::fs::write(&path, br#"{"version":1,"tag":"tiny@abc","dim":3,"people":[{"name":"Zero","centroid":[0.0,0.0,0.0],"faces":1}]}"#).unwrap();
        let mut zero = Prototypes::default();
        zero.reset("tiny@abc", 3, Some(path.clone()));
        assert!(zero.is_empty());

        // Rename updates key; merge drops stale prototypes.
        assert!(loaded.rename("Alice", "Alicia", false));
        assert!(loaded.get("Alice").is_none());
        assert_eq!(loaded.get("alicia").unwrap().name, "Alicia");
        loaded.set(PersonPrototype {
            name: "Bob".into(),
            centroid: vec![0.0, 1.0, 0.0].into(),
            faces: 2,
            selected: 2,
            samples: vec![sample(3, 0)],
            excluded: Vec::new(),
            trained_at: "2026-12-04".into(),
        });
        assert!(loaded.rename("Alicia", "Bob", true));
        assert!(loaded.get("alicia").is_none() && loaded.get("bob").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn trained(dir: &Path, limit: u64) -> Prototypes {
        let mut p = Prototypes { limit: Some(limit), ..Prototypes::default() };
        p.reset("m@1", 2, Some(dir.join("face-prototypes-m.json")));
        p
    }

    fn person(name: &str) -> PersonPrototype {
        PersonPrototype {
            name: name.to_string(),
            centroid: vec![1.0f32, 0.0].into(),
            faces: 1,
            selected: 1,
            samples: vec![sample(1, 0)],
            excluded: Vec::new(),
            trained_at: "2026-01-01".to_string(),
        }
    }

    #[test]
    fn a_file_over_the_limit_is_neither_written_nor_written_over() {
        let dir = lcc_testkit::TempDir::new("proto-limit");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("face-prototypes-m.json");
        let mut p = trained(&dir, 1 << 20);
        p.set(person("Ann"));
        p.save().unwrap();
        let bytes = std::fs::read(&file).unwrap();

        // at the limit it saves and loads; one byte under, neither
        let at = bytes.len() as u64;
        let exact = trained(&dir, at);
        assert_eq!((exact.len(), exact.problem()), (1, None));
        exact.save().unwrap();
        let mut under = trained(&dir, at - 1);
        assert_eq!(under.len(), 0);
        assert!(under.problem().unwrap().contains("left as it is"), "{:?}", under.problem());
        under.set(person("Bo"));
        assert!(under.save().is_err());
        under.remove("Bo");
        assert!(under.save().is_err(), "an empty set must not remove a file that wasn't read");
        assert_eq!(std::fs::read(&file).unwrap(), bytes);

        // a save that would pass the limit is refused and the old file stays
        let mut grown = trained(&dir, at);
        grown.set(person("Bo"));
        assert!(grown.save().unwrap_err().to_string().contains("read back"));
        assert_eq!(std::fs::read(&file).unwrap(), bytes);

        // clearing everything removes even a file that couldn't be read
        under.discard().unwrap();
        assert!(!file.exists());
        assert_eq!(under.problem(), None);
    }

    #[test]
    fn a_damaged_file_is_kept() {
        let dir = lcc_testkit::TempDir::new("proto-damaged");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("face-prototypes-m.json");
        std::fs::write(&file, b"{not json").unwrap();
        let mut p = trained(&dir, 1 << 20);
        assert!(p.problem().unwrap().contains("damaged"));
        p.set(person("Ann"));
        assert!(p.save().is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"{not json");
    }
}
