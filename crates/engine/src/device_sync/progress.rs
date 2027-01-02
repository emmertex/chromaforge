//! How far this device is from what it wants: per shared collection and over the library, the photos
//! it should hold at each [`Depth`] level and how many it does.
//!
//! The Sync screen reads the counts on every status call, and the library has tens of thousands of
//! photos, so they are not rebuilt per call: they are kept in [`Lib`] and valid for one
//! [`Lib::generation`] (any change to the replica bumps it). A file arriving ([`Job::Got`], one per
//! file during an exchange) only moves one photo's counts, so it updates them in place instead of
//! counting again ([`got`]). Counting is generic over [`Depth::LEVELS`]: a new depth adds a level.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use lcc_sync::Replica;
use lcc_sync::pill::Depth;
use lcc_sync::replica::PhotoEntry;
use serde_json::{Value, json};

use super::{Lib, lock, touched};

/// Photos wanted and held at each level of [`Depth::LEVELS`], and the photos counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    /// Photos in the collection (all of them, wanted or not); over the library, the photos wanted at all.
    pub photos: usize,
    /// Photos wanted at least at level `i`.
    pub wants: [usize; Depth::LEVELS.len()],
    /// Of those, the photos held at least at level `i`.
    pub has: [usize; Depth::LEVELS.len()],
    /// Of the photos wanted at least at level `i` and not held at it, those whose owner can't supply them.
    pub gone: [usize; Depth::LEVELS.len()],
    /// Of the photos wanted, those whose record has arrived.
    pub records: usize,
}

impl Counts {
    fn add(&mut self, wanted: Depth, have: Depth, gone: bool) {
        for (i, d) in Depth::LEVELS.iter().enumerate() {
            if wanted >= *d {
                self.wants[i] += 1;
                if have >= *d {
                    self.has[i] += 1;
                } else if gone {
                    self.gone[i] += 1;
                }
            }
        }
    }

    /// A photo went from holding `old` to `new` of what is wanted at `wanted`.
    fn moved(&mut self, wanted: Depth, old: Depth, new: Depth) {
        for (i, d) in Depth::LEVELS.iter().enumerate() {
            if wanted >= *d && old < *d && new >= *d {
                self.has[i] += 1;
            }
        }
    }

    /// Counts a photo wanted at `wanted` (not [`Depth::None`]); `record`: what is held of it, once its record is here.
    fn count(&mut self, wanted: Depth, record: Option<&PhotoEntry>, gone: bool) {
        self.add(wanted, record.map_or(Depth::None, |p| p.have), gone);
        self.records += usize::from(record.is_some());
    }

    /// `{have, want}`: the records of the photos wanted (every one of them is wanted at the first level).
    pub fn details(&self) -> Value {
        json!({"have": self.records, "want": self.wants.first().copied().unwrap_or(0)})
    }

    /// `[{depth, have, want}]` for each level something is wanted at (shallowest first), with `gone` where some of
    /// what is missing can't be had.
    pub fn json(&self) -> Value {
        let levels: Vec<Value> = Depth::LEVELS
            .iter()
            .enumerate()
            .filter(|(i, _)| self.wants[*i] > 0)
            .map(|(i, d)| {
                let mut level = json!({"depth": d, "have": self.has[i], "want": self.wants[i]});
                if self.gone[i] > 0
                    && let Some(o) = level.as_object_mut()
                {
                    o.insert("gone".into(), json!(self.gone[i]));
                }
                level
            })
            .collect();
        Value::Array(levels)
    }
}

/// The counts for one [`Lib::generation`].
#[derive(Default)]
pub(crate) struct Progress {
    /// The generation these were counted for (0: none yet).
    generation: u64,
    /// Over the photos this device takes from other devices' collections.
    pub total: Counts,
    /// By collection id.
    pub colls: HashMap<String, Counts>,
    /// By device id, the photos it can't supply, by the depth they are wanted at.
    pub lacks: BTreeMap<String, BTreeMap<Depth, usize>>,
    /// How many times the library was counted (tests: the cache holds).
    pub recounts: u64,
}

impl Progress {
    /// `{<device>: {<depth>: n}}`.
    pub fn lacks_json(&self) -> Value {
        let of = |depths: &BTreeMap<Depth, usize>| {
            Value::Object(depths.iter().filter_map(|(d, n)| Some((json!(d).as_str()?.to_string(), json!(n)))).collect())
        };
        Value::Object(self.lacks.iter().map(|(id, depths)| (id.clone(), of(depths))).collect())
    }
}

/// The owners of the collections this device takes `key` from (devices, not Immich servers).
fn owners<'a>(r: &'a Replica, key: &'a str) -> BTreeSet<&'a str> {
    let me = r.device.as_str();
    r.collections_of(key).filter(|c| c.owner != me && !c.is_immich() && c.depth_for(me) > Depth::None).map(|c| c.owner.as_str()).collect()
}

/// The photos that can't be had as things stand: every owner it is taken from answered that it can't supply it at the
/// depth it is wanted at now.
fn unavailable<'a>(r: &'a Replica, lacking: &'a HashMap<(String, String), Depth>) -> HashSet<&'a str> {
    lacking
        .keys()
        .map(|(_, key)| key.as_str())
        .filter(|key| {
            let wanted = r.depth_from_peers(key);
            let owners = owners(r, key);
            !owners.is_empty() && owners.iter().all(|o| lacking.get(&(o.to_string(), key.to_string())) == Some(&wanted))
        })
        .collect()
}

/// A collection this device owns holds nothing it lacks, so it is left out of what is wanted (its
/// row shows its size only), as are the collections it takes nothing of.
fn count(r: &Replica, lacking: &HashMap<(String, String), Depth>) -> Progress {
    let gone = unavailable(r, lacking);
    let me = r.device.as_str();
    let mut wanted: HashMap<&str, Depth> = HashMap::new();
    let mut colls = HashMap::with_capacity(r.collections.len());
    for (id, e) in &r.collections {
        let c = &e.c;
        let d = if c.owner == me { Depth::None } else { c.depth_for(me) };
        let mut n = Counts::default();
        for key in r.members_of(id) {
            n.photos += 1;
            if d > Depth::None {
                // (a photo is listed by its membership before its record comes: only the record makes an entry)
                n.count(d, r.photos.get(key), gone.contains(key.as_str()));
                let w = wanted.entry(key.as_str()).or_insert(Depth::None);
                *w = (*w).max(d);
            }
        }
        colls.insert(id.clone(), n);
    }
    let mut total = Counts::default();
    let mut lacks: BTreeMap<String, BTreeMap<Depth, usize>> = BTreeMap::new();
    for (key, w) in wanted {
        total.photos += 1;
        let record = r.photos.get(key);
        let lacked = gone.contains(key);
        total.count(w, record, lacked);
        if lacked && record.map_or(Depth::None, |p| p.have) < w {
            for owner in owners(r, key) {
                *lacks.entry(owner.to_string()).or_default().entry(w).or_default() += 1;
            }
        }
    }
    Progress { total, colls, lacks, ..Progress::default() }
}

/// The counts for the replica as it is now, counted again only if it changed since they were last read.
pub(crate) fn current(lib: &Lib) -> std::sync::MutexGuard<'_, Progress> {
    let mut p = lock(&lib.progress);
    if p.generation != lib.generation {
        let counted = count(&lib.replica, &lib.lacking);
        (p.total, p.colls, p.lacks) = (counted.total, counted.colls, counted.lacks);
        p.generation = lib.generation;
        p.recounts += 1;
    }
    p
}

/// File `key` arrived: the photo now holds `new` instead of `old`. Updates the counts in place when
/// they are current (else the next read counts afresh), and marks the replica changed.
pub(crate) fn got(lib: &mut Lib, key: &str, old: Depth, new: Depth) {
    let r = &lib.replica;
    let me = r.device.as_str();
    let mut p = lock(&lib.progress);
    let current = p.generation == lib.generation;
    if current && new > old {
        let mut wanted = Depth::None;
        for (id, e) in &r.collections {
            if e.c.owner == me || !r.members.get(id).and_then(|m| m.get(key)).is_some_and(|m| m.on.v) {
                continue;
            }
            let d = e.c.depth_for(me);
            wanted = wanted.max(d);
            if let Some(n) = p.colls.get_mut(id) {
                n.moved(d, old, new);
            }
        }
        p.total.moved(wanted, old, new);
    }
    drop(p);
    touched(lib);
    if current {
        lock(&lib.progress).generation = lib.generation;
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use lcc_sync::clock::{Lww, Stamp};
    use lcc_sync::model::{Collection, CollectionKind, Grant, Take};
    use lcc_sync::replica::{CollEntry, MemberEntry};

    use super::*;

    fn lib() -> Lib {
        let mut r = Replica::new("me");
        let mut add = |id: &str, owner: &str, take: Take, keys: &[&str]| {
            let mut c = Collection::new(id, owner, CollectionKind::Album, id, None, Grant::Sync, Stamp::ZERO);
            if owner != "me" {
                c.takes.insert("me".into(), Lww::new(take, Stamp::ZERO));
            }
            r.collections.insert(id.into(), CollEntry { c, seq: 0, via: None });
            for k in keys {
                r.members.entry(id.into()).or_default().insert((*k).into(), MemberEntry { on: Lww::new(true, Stamp::ZERO), seq: 0, via: None });
            }
        };
        add("c1", "other", Take::FullQuality, &["k1", "k2"]);
        add("c2", "other", Take::Previews, &["k2", "k3"]);
        add("c3", "other", Take::Thumbnails, &["k3", "k6"]);
        add("mine", "me", Take::None, &["k4"]);
        add("none", "other", Take::None, &["k5"]);
        let have = |d| PhotoEntry { have: d, ..Default::default() };
        r.photos.insert("k1".into(), have(Depth::Preview));
        r.photos.insert("k4".into(), have(Depth::Full));
        r.photos.insert("k6".into(), have(Depth::Thumb));
        // (k2, k3, k5: known, not here yet)
        for k in ["k2", "k3", "k5"] {
            r.photos.insert(k.into(), have(Depth::None));
        }
        Lib::new(PathBuf::from("unused"), r)
    }

    /// `wants` and `has` per level: thumbnail, preview, original.
    fn at(n: &Counts, photos: usize, wants: [usize; 3], has: [usize; 3]) {
        assert_eq!((n.photos, n.wants, n.has), (photos, wants, has));
    }

    #[test]
    fn counts_are_per_depth_level_and_leave_out_what_isnt_taken() {
        let lib = lib();
        let p = current(&lib);
        at(&p.colls["c1"], 2, [2, 2, 2], [1, 1, 0]);
        at(&p.colls["c2"], 2, [2, 2, 0], [0, 0, 0]);
        at(&p.colls["c3"], 2, [2, 0, 0], [1, 0, 0]);
        // (this device's own collection holds what it lacks of nothing; one it takes nothing of wants nothing)
        at(&p.colls["mine"], 1, [0, 0, 0], [0, 0, 0]);
        at(&p.colls["none"], 1, [0, 0, 0], [0, 0, 0]);
        // k1, k2 want the original (c1), k3 a preview (c2 over c3), k6 a thumbnail
        at(&p.total, 4, [4, 3, 2], [2, 1, 0]);
        assert_eq!(
            p.colls["c1"].json(),
            json!([
                {"depth": "thumb", "have": 1, "want": 2},
                {"depth": "preview", "have": 1, "want": 2},
                {"depth": "full", "have": 0, "want": 2}
            ]),
            "every level up to the one taken, in depth order"
        );
        assert_eq!(p.colls["c2"].json(), json!([{"depth": "thumb", "have": 0, "want": 2}, {"depth": "preview", "have": 0, "want": 2}]));
        assert_eq!(p.colls["c3"].json(), json!([{"depth": "thumb", "have": 1, "want": 2}]), "a level nothing is wanted at is left out");
        assert_eq!(p.colls["mine"].json(), json!([]));
    }

    /// Collections that take different depths: each counts what can't be had at its own, the total each photo once, and
    /// an answer about another depth than the one wanted now says nothing.
    #[test]
    fn what_cant_be_had_is_counted_at_each_collections_depth() {
        let mut lib = lib();
        let lack = |lib: &mut Lib, key: &str, d: Depth| {
            lib.lacking.insert(("other".into(), key.into()), d);
            lib.generation += 1;
        };
        lack(&mut lib, "k2", Depth::Full);
        lack(&mut lib, "k3", Depth::Preview);
        // (asked at a thumbnail once; the original is wanted now)
        lack(&mut lib, "k1", Depth::Thumb);
        let p = current(&lib);
        assert_eq!((p.total.wants, p.total.has, p.total.gone), ([4, 3, 2], [2, 1, 0], [2, 2, 1]));
        assert_eq!(p.colls["c1"].gone, [1, 1, 1]);
        assert_eq!(p.colls["c2"].gone, [2, 2, 0]);
        assert_eq!(p.colls["c3"].gone, [1, 0, 0]);
        assert_eq!(p.lacks_json(), json!({"other": {"preview": 1, "full": 1}}));
        assert_eq!(p.colls["c3"].json(), json!([{"depth": "thumb", "have": 1, "want": 2, "gone": 1}]));
    }

    #[test]
    fn a_file_arriving_updates_the_counts_in_place_and_anything_else_recounts() {
        let mut lib = lib();
        assert_eq!(current(&lib).recounts, 1);
        assert_eq!(current(&lib).recounts, 1, "read again with the replica unchanged: not counted again");
        // k1 gets its original, k2 a preview (the replica is told first, as `Job::Got` does)
        for (key, old, new) in [("k1", Depth::Preview, Depth::Full), ("k2", Depth::None, Depth::Preview), ("k3", Depth::None, Depth::Thumb)] {
            lib.replica.set_have(key, new);
            got(&mut lib, key, old, new);
        }
        let incremental = {
            let p = current(&lib);
            assert_eq!(p.recounts, 1, "files arriving don't recount the library");
            (p.total, p.colls.clone())
        };
        at(&incremental.1["c1"], 2, [2, 2, 2], [2, 2, 1]);
        at(&incremental.1["c2"], 2, [2, 2, 0], [2, 1, 0]);
        at(&incremental.1["c3"], 2, [2, 0, 0], [2, 0, 0]);
        // exactly what counting the changed replica afresh says
        let fresh = count(&lib.replica, &lib.lacking);
        assert_eq!((incremental.0, incremental.1), (fresh.total, fresh.colls));
        // another kind of change counts afresh
        touched(&mut lib);
        assert_eq!(current(&lib).recounts, 2);
    }

    /// Which photos are in a collection comes before their records: they are wanted, and their details aren't here.
    #[test]
    fn details_count_the_records_that_arrived() {
        let mut lib = lib();
        let records = std::mem::take(&mut lib.replica.photos);
        let details = |lib: &Lib| {
            let p = current(lib);
            (p.total.details(), p.colls["c1"].details(), p.colls["mine"].details(), p.colls["none"].details())
        };
        let n = |have: usize, want: usize| json!({"have": have, "want": want});
        assert_eq!(details(&lib), (n(0, 4), n(0, 2), n(0, 0), n(0, 0)), "members known, no records yet");
        // k2's record comes (as a merged one does), then the rest
        lib.replica.photos.insert("k2".into(), PhotoEntry::default());
        touched(&mut lib);
        assert_eq!(details(&lib), (n(1, 4), n(1, 2), n(0, 0), n(0, 0)));
        lib.replica.photos = records;
        touched(&mut lib);
        assert_eq!(details(&lib), (n(4, 4), n(2, 2), n(0, 0), n(0, 0)));
        // a file arriving updates in place and leaves the records as they are
        lib.replica.set_have("k2", Depth::Preview);
        got(&mut lib, "k2", Depth::None, Depth::Preview);
        assert_eq!(details(&lib), (n(4, 4), n(2, 2), n(0, 0), n(0, 0)));
    }

    #[test]
    fn a_stale_cache_is_left_to_be_recounted_when_a_file_arrives() {
        let mut lib = lib();
        // (nothing read yet since a change: the counts aren't current, so they aren't patched)
        lib.generation += 1;
        lib.replica.set_have("k2", Depth::Preview);
        got(&mut lib, "k2", Depth::None, Depth::Preview);
        let p = current(&lib);
        assert_eq!(p.recounts, 1);
        at(&p.colls["c1"], 2, [2, 2, 2], [2, 2, 0]);
    }

    /// A library of 47,000 photos: counting once costs tens of ms, a status read after that doesn't
    /// count again (run with `--nocapture` for the timings).
    #[test]
    fn a_status_read_of_a_large_library_does_not_count_it_again() {
        let mut r = Replica::new("me");
        let mut c = Collection::new("big", "other", CollectionKind::Album, "Big", None, Grant::Sync, Stamp::ZERO);
        c.takes.insert("me".into(), Lww::new(Take::FullQuality, Stamp::ZERO));
        r.collections.insert("big".into(), CollEntry { c, seq: 0, via: None });
        for i in 0..47_000 {
            let key = format!("sha1:{i:040}");
            r.members.entry("big".into()).or_default().insert(key.clone(), MemberEntry { on: Lww::new(true, Stamp::ZERO), seq: 0, via: None });
            r.photos.insert(key, PhotoEntry { have: if i % 3 == 0 { Depth::Preview } else { Depth::None }, ..Default::default() });
        }
        let lib = Lib::new(PathBuf::from("unused"), r);
        let t = std::time::Instant::now();
        let first = current(&lib).total;
        let counted = t.elapsed();
        let t = std::time::Instant::now();
        for _ in 0..1000 {
            assert_eq!(current(&lib).total, first);
        }
        let cached = t.elapsed() / 1000;
        eprintln!("47,000 photos: counted in {counted:?}, a cached read takes {cached:?}");
        at(&first, 47_000, [47_000; 3], [15_667, 15_667, 0]);
        assert_eq!(current(&lib).recounts, 1);
    }
}
