//! The named faces recognition matches against (issue #1886): every person's confirmed faces, narrowed to the
//! subset their trained prototype chose and widened again by the faces confirmed since, so a prototype never
//! stops a name given later from teaching. A prototype whose training faces have since been renamed, moved to
//! someone else or removed is reported as stale, and the person's faces are used exactly as the library holds
//! them, so an un-trained face stops counting at once.
//!
//! Everyone is matched the same way — a mean over their own embeddings (`matching::rank_top`'s top-`n`) — so
//! training a person never moves them onto a different scale than the people around them.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use lcc_geom::Rect;
use lcc_meta::RegionKind;

use crate::Session;

/// The faces recognition knows one person by.
#[derive(Clone, Debug, Default)]
pub(crate) struct PersonFaces {
    /// How the library spells the name (from the first confirmed face that carries it).
    pub name: String,
    /// The embedded confirmed faces to match against, in library order.
    pub faces: Vec<(u64, usize, Arc<[f32]>)>,
    /// The trained centroid, kept for a person whose faces lost their embeddings (a pruned or rebuilt cache):
    /// it is the only trace of what they look like left.
    pub centroid: Option<Arc<[f32]>>,
    /// The training no longer fits the person's named faces: a face it was trained on has since been renamed,
    /// moved to someone else or removed. The faces above are then used as the library holds them today, and what
    /// the training left out no longer applies (the recorded faces are not the ones the library holds).
    pub stale: bool,
}

impl PersonFaces {
    /// The embeddings [`matching::rank_top`] takes for this person: their faces, or the centroid when the
    /// faces have no embeddings left.
    pub fn embeddings(&self) -> Vec<Arc<[f32]>> {
        if !self.faces.is_empty() {
            self.faces.iter().map(|(_, _, e)| e.clone()).collect()
        } else {
            self.centroid.iter().cloned().collect()
        }
    }
}

/// Every person recognition can match against, by canonical key ([`crate::face_prototypes::person_key`]),
/// in a stable order (sorted by key), each with their faces sorted by photo and region.
pub(crate) fn people(s: &Session) -> Vec<(String, PersonFaces)> {
    // the faces the library holds under each person's name now, embedded or not
    let mut named: HashMap<String, (String, Vec<((u64, usize), Rect, Option<Arc<[f32]>>)>)> = HashMap::new();
    for photo in s.catalog.photos().filter(|ph| ph.in_library()) {
        for (index, region) in photo.meta.regions.iter().enumerate().filter(|(_, r)| r.kind == RegionKind::Face) {
            let Some(name) = region.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) else { continue };
            let embedding = s.faces.index.get(photo.id.0, &region.rect).cloned();
            let entry = named.entry(crate::face_prototypes::person_key(name)).or_insert_with(|| (name.to_string(), Vec::new()));
            entry.1.push(((photo.id.0, index), region.rect, embedding));
        }
    }
    let mut out: Vec<(String, PersonFaces)> = Vec::with_capacity(named.len());
    for (key, (name, mut faces)) in named {
        faces.sort_by_key(|((photo, index), _, _)| (*photo, *index));
        let prototype = s.faces.prototypes.get(&key);
        let excluded: HashSet<(u64, usize)> =
            prototype.map(|p| p.excluded.iter().map(|x| (x.photo, x.index)).collect()).unwrap_or_default();
        let stale = prototype.is_some_and(|p| {
            let present: HashMap<(u64, usize), Rect> = faces.iter().map(|((photo, index), rect, _)| ((*photo, *index), *rect)).collect();
            !p.is_current(&present)
        });
        let mut keep = Vec::with_capacity(faces.len());
        for ((photo, index), _, embedding) in faces {
            // what the training left out only counts while it still describes the faces the library holds
            if !stale && excluded.contains(&(photo, index)) {
                continue;
            }
            if let Some(e) = embedding {
                keep.push((photo, index, e));
            }
        }
        // a person with nothing left to match on falls back to their trained centroid
        let centroid = prototype.filter(|_| keep.is_empty()).map(|p| p.centroid.clone());
        out.push((key, PersonFaces { name, faces: keep, centroid, stale }));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The gallery the suggestion scan ranks against: one entry per face recognition uses, and a person's centroid
/// (photo 0, index 0) when none of their faces has an embedding left.
pub(crate) fn references(s: &Session) -> Vec<(String, u64, usize, Arc<[f32]>)> {
    let mut out = Vec::new();
    for (_, person) in people(s) {
        if person.faces.is_empty() {
            if let Some(centroid) = person.centroid {
                out.push((person.name.clone(), 0, 0, centroid));
            }
            continue;
        }
        for (photo, index, embedding) in person.faces {
            out.push((person.name.clone(), photo, index, embedding));
        }
    }
    out
}

/// The people whose trained prototype no longer fits their named faces, by canonical key.
pub(crate) fn stale(s: &Session) -> HashSet<String> {
    people(s).into_iter().filter(|(_, person)| person.stale).map(|(key, _)| key).collect()
}
