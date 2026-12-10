//! Remembered objects ("Wedding dress", "Groom's suit"): what the photographer taught, kept as
//! `concepts.json` in the library (like `people.json`). Each example is opaque JSON here
//! (`lcc_segment::concept::Example`: SAM 2.1 feature prototypes and colours of one taught
//! selection; the AI crate isn't in every build).

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const FILE: &str = "concepts.json";
const MAX_BYTES: usize = 64 << 20;
/// Examples a concept keeps (the oldest go first).
pub const MAX_EXAMPLES: usize = 12;
/// Objects the store holds (`teach` refuses a new one past this; a file that holds more loads whole).
pub const MAX_CONCEPTS: usize = 500;
/// Longest name of an object, in characters.
pub const MAX_NAME: usize = 120;
/// The file format this build reads and writes; a file with a higher number is left alone.
const VERSION: u32 = 1;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Concept {
    pub name: String,
    #[serde(default)]
    pub examples: Vec<Value>,
    /// The photos it was taught on (for the list; ids).
    #[serde(default)]
    pub photos: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConceptStore {
    pub version: u32,
    #[serde(default)]
    pub concepts: Vec<Concept>,
}

impl Default for ConceptStore {
    fn default() -> Self {
        ConceptStore { version: VERSION, concepts: Vec::new() }
    }
}

/// Two names are one object when they differ only in case (any script) and surrounding spaces.
fn same(a: &str, b: &str) -> bool {
    a.trim() == b.trim() || a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// A name the store takes: trimmed, not empty, at most [`MAX_NAME`] characters. The one rule of
/// teach, rename and the commands.
pub fn clean_name(name: &str) -> Result<&str, String> {
    let n = name.trim();
    if n.is_empty() || n.chars().count() > MAX_NAME {
        return Err(format!("give the object a name (at most {MAX_NAME} characters)"));
    }
    Ok(n)
}

impl ConceptStore {
    /// Read a file's bytes. Nothing is cut: a store is as large as its file ([`MAX_BYTES`]), and a
    /// file written by a newer version is refused, not read as this one and rewritten without
    /// what it added.
    pub fn from_bytes(bytes: &[u8]) -> Result<ConceptStore, String> {
        if bytes.len() > MAX_BYTES {
            return Err(format!("{FILE} is unexpectedly large ({} MB)", bytes.len() >> 20));
        }
        let s: ConceptStore = serde_json::from_slice(bytes).map_err(|e| format!("{FILE} is damaged: {e}"))?;
        if s.version > VERSION {
            return Err(format!("{FILE} was written by a newer version ({} instead of {VERSION}), so this one leaves it alone", s.version));
        }
        Ok(s)
    }

    /// The file's bytes; an error when they could not be written or would not be read back
    /// (over [`MAX_BYTES`]).
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        let bytes = serde_json::to_vec(self).map_err(|e| format!("couldn't write {FILE}: {e}"))?;
        if bytes.len() > MAX_BYTES {
            return Err(format!("the remembered objects are too large to save ({} MB, at most {})", bytes.len() >> 20, MAX_BYTES >> 20));
        }
        Ok(bytes)
    }

    pub fn get(&self, name: &str) -> Option<&Concept> {
        self.concepts.iter().find(|c| same(&c.name, name))
    }

    /// Add an example to `name` (created when new). → how many examples it has.
    pub fn teach(&mut self, name: &str, photo: u64, example: Value) -> Result<usize, String> {
        let name = clean_name(name)?;
        let i = match self.concepts.iter().position(|c| same(&c.name, name)) {
            Some(i) => i,
            None => {
                if self.concepts.len() >= MAX_CONCEPTS {
                    return Err("too many remembered objects".into());
                }
                self.concepts.push(Concept { name: name.into(), ..Default::default() });
                self.concepts.len() - 1
            }
        };
        let c = self.concepts.get_mut(i).ok_or("no such object")?;
        c.examples.push(example);
        if !c.photos.contains(&photo) {
            c.photos.push(photo);
        }
        let n = c.examples.len();
        if n > MAX_EXAMPLES {
            c.examples.drain(..n - MAX_EXAMPLES);
        }
        Ok(c.examples.len())
    }

    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), String> {
        let to = clean_name(to)?;
        if !same(from, to) && self.get(to).is_some() {
            return Err(format!("an object called “{to}” exists already"));
        }
        let c = self.concepts.iter_mut().find(|c| same(&c.name, from)).ok_or_else(|| format!("no object called “{from}”"))?;
        c.name = to.into();
        Ok(())
    }

    /// Add `other`'s objects: the same name (any case) is one object, its examples added (the newest
    /// [`MAX_EXAMPLES`] kept, the same example once). → objects added or grown.
    pub fn merge(&mut self, other: ConceptStore) -> usize {
        let mut changed = 0;
        for theirs in other.concepts {
            let room = self.concepts.len() < MAX_CONCEPTS;
            match self.concepts.iter_mut().find(|c| same(&c.name, &theirs.name)) {
                Some(mine) => {
                    let before = mine.examples.len();
                    for ex in theirs.examples {
                        if !mine.examples.contains(&ex) {
                            mine.examples.push(ex);
                        }
                    }
                    for p in theirs.photos {
                        if !mine.photos.contains(&p) {
                            mine.photos.push(p);
                        }
                    }
                    let n = mine.examples.len();
                    if n > MAX_EXAMPLES {
                        mine.examples.drain(..n - MAX_EXAMPLES);
                    }
                    if n != before {
                        changed += 1;
                    }
                }
                None if room => {
                    self.concepts.push(theirs);
                    changed += 1;
                }
                None => {}
            }
        }
        changed
    }

    pub fn forget(&mut self, name: &str) -> bool {
        let n = self.concepts.len();
        self.concepts.retain(|c| !same(&c.name, name));
        n != self.concepts.len()
    }
}

/// The store on the session: loaded when first needed, saved on every change; a damaged file is
/// left as it is and never overwritten.
#[derive(Default)]
pub(crate) struct ConceptState {
    loaded_for: Option<Option<std::path::PathBuf>>,
    store: ConceptStore,
    /// Why the file can't be read (or is newer than this build), for the person: while this is set the file is
    /// never overwritten.
    blocked: Option<String>,
}

impl crate::Session {
    fn concepts_load(&mut self) {
        let dir = self.library.as_ref().map(|l| l.dir.clone());
        if self.concepts.loaded_for.as_ref() == Some(&dir) {
            return;
        }
        self.concepts = ConceptState { loaded_for: Some(dir), ..Default::default() };
        let Some(lib) = self.library.as_mut() else { return };
        match lib.read_file(FILE) {
            Ok(None) => {}
            Ok(Some(bytes)) => match ConceptStore::from_bytes(&bytes) {
                Ok(s) => self.concepts.store = s,
                Err(e) => {
                    log::error!("{e}");
                    self.concepts.blocked = Some(format!("{e}."));
                }
            },
            Err(e) => {
                log::error!("{FILE}: {e}");
                self.concepts.blocked = Some(format!("{FILE} couldn't be read: {e}."));
            }
        }
    }

    /// The remembered objects, empty when the file can't be read: for tests; the commands ask
    /// `concept_store_checked`, which says why.
    #[cfg(test)]
    pub(crate) fn concept_store(&mut self) -> &ConceptStore {
        self.concepts_load();
        &self.concepts.store
    }

    /// The remembered objects, or why they can't be read: a damaged, oversized or newer file is
    /// an error here, not an empty list.
    pub fn concept_store_checked(&mut self) -> Result<&ConceptStore, String> {
        self.concepts_load();
        match &self.concepts.blocked {
            Some(why) => Err(why.clone()),
            None => Ok(&self.concepts.store),
        }
    }

    /// Change the remembered objects and save them: all or nothing (the change is made on a copy
    /// that replaces the store once the file is written). A change that changes nothing (a forget of
    /// a name that isn't there, a refused rename) writes nothing. A session with no library has no
    /// file: the objects live as long as it does.
    pub fn with_concepts<T>(&mut self, f: impl FnOnce(&mut ConceptStore) -> T) -> Result<T, String> {
        self.concepts_load();
        if let Some(why) = &self.concepts.blocked {
            return Err(format!("{why} It isn't overwritten; move it aside to start a new one."));
        }
        let mut next = self.concepts.store.clone();
        let out = f(&mut next);
        if next == self.concepts.store {
            return Ok(out);
        }
        let bytes = next.to_bytes()?;
        if let Some(lib) = self.library.as_mut() {
            lib.write_file(FILE, &bytes).map_err(|e| format!("couldn't save {FILE}: {e}"))?;
        }
        self.concepts.store = next;
        Ok(out)
    }

    /// Add a learned example to remembered object `name`. → how many examples it has.
    pub fn store_concept_example(&mut self, name: &str, photo: lcc_catalog::PhotoId, example: Value) -> Result<usize, String> {
        self.with_concepts(|st| st.teach(name, photo.0, example))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn teach_rename_forget() {
        let mut s = ConceptStore::default();
        assert_eq!(s.teach("Wedding dress", 1, Value::Null).unwrap(), 1);
        assert_eq!(s.teach("wedding DRESS", 2, Value::Null).unwrap(), 2);
        for i in 0..20 {
            s.teach("Wedding dress", 3 + i, Value::Null).unwrap();
        }
        assert_eq!(s.get("Wedding dress").unwrap().examples.len(), MAX_EXAMPLES);
        assert!(s.teach(" ", 1, Value::Null).is_err());
        s.teach("Suit", 1, Value::Null).unwrap();
        assert!(s.rename("Suit", "wedding dress").is_err());
        s.rename("Suit", "Groom's suit").unwrap();
        assert!(s.get("groom's suit").is_some());
        assert!(s.forget("GROOM'S SUIT"));
        assert!(ConceptStore::from_bytes(b"[1,2").is_err());
        // merging: one object per name, examples added once
        let mut other = ConceptStore::default();
        other.teach("WEDDING DRESS", 9, Value::from(1)).unwrap();
        other.teach("Veil", 9, Value::from(2)).unwrap();
        let mut mine = ConceptStore::default();
        mine.teach("Wedding dress", 1, Value::from(1)).unwrap();
        assert_eq!(mine.merge(other.clone()), 1);
        assert_eq!(mine.concepts.len(), 2);
        assert_eq!(mine.get("wedding dress").unwrap().examples.len(), 1);
        assert_eq!(mine.merge(other), 0, "twice is once");
        assert_eq!(ConceptStore::from_bytes(&s.to_bytes().unwrap()).unwrap(), s);
    }

    /// Name length: 120 characters are fine, 121 are not (characters, not bytes), for teach and rename.
    #[test]
    fn name_length_is_pinned_at_below_and_above() {
        let mut s = ConceptStore::default();
        let ok = "é".repeat(MAX_NAME); // 240 bytes
        assert_eq!(s.teach(&ok, 1, Value::Null).unwrap(), 1);
        assert!(s.teach(&"é".repeat(MAX_NAME + 1), 1, Value::Null).is_err());
        assert!(s.teach(&format!("  {ok}  "), 1, Value::Null).is_ok(), "spaces around do not count");
        s.teach("Short", 1, Value::Null).unwrap();
        assert!(s.rename("Short", &"x".repeat(MAX_NAME + 1)).is_err(), "rename has the same limit");
        s.rename("Short", &"x".repeat(MAX_NAME)).unwrap();
        assert!(s.rename(&"x".repeat(MAX_NAME), "  ").is_err());
    }

    /// 500 objects are the most `teach` makes (a 501st is refused, a 500th's examples still grow); 12 examples the most kept.
    #[test]
    fn object_and_example_caps_are_pinned_at_below_and_above() {
        let mut s = ConceptStore::default();
        for i in 0..MAX_CONCEPTS - 1 {
            s.teach(&format!("Object {i}"), 1, Value::Null).unwrap();
        }
        s.teach("The 500th", 1, Value::Null).unwrap();
        assert_eq!(s.concepts.len(), MAX_CONCEPTS);
        assert!(s.teach("The 501st", 1, Value::Null).is_err());
        assert_eq!(s.concepts.len(), MAX_CONCEPTS);
        assert_eq!(s.teach("the 500TH", 2, Value::Null).unwrap(), 2, "an existing object still learns");
        let mut n = 0;
        for i in 0..MAX_EXAMPLES + 1 {
            n = s.teach("The 500th", 3, Value::from(i)).unwrap();
        }
        assert_eq!(n, MAX_EXAMPLES, "the oldest go");
        let c = s.get("The 500th").unwrap();
        // 2 examples and 13 more: the 3 oldest are gone, the newest is last
        assert_eq!(c.examples.first(), Some(&Value::from(1)));
        assert_eq!(c.examples.last(), Some(&Value::from(MAX_EXAMPLES)));
    }

    /// A file is read whole: more objects or examples than a teach would make are not cut on load, so
    /// the next change does not delete them.
    #[test]
    fn a_file_with_more_than_the_caps_loads_whole() {
        let concept = |i: usize| Concept { name: format!("o{i}"), examples: (0..MAX_EXAMPLES + 3).map(Value::from).collect(), photos: vec![] };
        let big = ConceptStore { concepts: (0..MAX_CONCEPTS + 1).map(concept).collect(), ..Default::default() };
        let back = ConceptStore::from_bytes(&big.to_bytes().unwrap()).unwrap();
        assert_eq!(back, big);
        assert_eq!(back.concepts.len(), MAX_CONCEPTS + 1);
        assert_eq!(back.concepts[0].examples.len(), MAX_EXAMPLES + 3);
    }

    /// A newer file is refused (it would be rewritten without what it added); this version and older are read.
    #[test]
    fn a_newer_file_is_refused_and_the_current_version_is_read() {
        assert!(ConceptStore::from_bytes(br#"{"version":1,"concepts":[]}"#).is_ok());
        assert!(ConceptStore::from_bytes(br#"{"version":0,"concepts":[]}"#).is_ok());
        let e = ConceptStore::from_bytes(br#"{"version":2,"concepts":[{"name":"x","added":1}]}"#).unwrap_err();
        assert!(e.contains("newer"), "{e}");
        assert!(ConceptStore::from_bytes(br#"{"concepts":[]}"#).is_err(), "no version: damaged");
    }

    /// A store too large to read back is not written (the next load would refuse it).
    #[test]
    fn a_store_too_large_to_load_is_not_saved() {
        let mut s = ConceptStore::default();
        s.teach("Big", 1, Value::String("x".repeat(MAX_BYTES + 1))).unwrap();
        let e = s.to_bytes().unwrap_err();
        assert!(e.contains("too large"), "{e}");
    }

    /// Names that differ only in case are one object in any script.
    #[test]
    fn names_fold_case_beyond_ascii() {
        let mut s = ConceptStore::default();
        s.teach("Ärmel", 1, Value::Null).unwrap();
        assert_eq!(s.teach("ärmel", 2, Value::Null).unwrap(), 2);
        assert_eq!(s.concepts.len(), 1);
    }

    /// A change that can't be saved is not kept in memory either (and is not reported as done).
    #[test]
    fn a_change_that_cannot_be_saved_leaves_the_store_as_it_was() {
        let mut s = crate::Session::with_demo();
        s.with_concepts(|st| st.teach("Dress", 1, Value::Null)).unwrap().unwrap();
        // an example too big for the file
        let r = s.with_concepts(|st| st.teach("Veil", 1, Value::String("x".repeat(65 << 20))));
        assert!(r.is_err(), "too large to save");
        let names: Vec<String> = s.concept_store().concepts.iter().map(|c| c.name.clone()).collect();
        assert_eq!(names, ["Dress"], "the failed change did not stay");
        s.execute("concepts.rename", &serde_json::json!({"from": "Dress", "to": "Gown"})).unwrap();
        assert_eq!(s.concept_store().concepts[0].name, "Gown");
    }
}
