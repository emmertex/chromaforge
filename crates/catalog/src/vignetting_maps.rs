//! Vignetting calibration maps (LCC "Uniform Light"), keyed by canonical-JSON SHA-256 (`VignettingMapId::of`).
//! Append-only: never removed by ops/undo/save; `withdrawn` hides from Apply without breaking existing users.
//! Portable settings omit photo links; `reference_photo` verifies stored `PhotoId` against `source.sha1` (fallback: SHA-1 scan).

use std::collections::HashMap;
use std::sync::Arc;

use lcc_develop::{DevelopSettings, EmbeddedVignettingMap, VignettingMapId};
use serde::{Deserialize, Serialize};

use crate::{Catalog, Photo, PhotoId};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VignettingMapRecord {
    pub map: EmbeddedVignettingMap,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo: Option<PhotoId>,
    /// ISO 8601.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub added: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withdrawn: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReferenceState {
    Reference,
    Withdrawn,
}

impl ReferenceState {
    pub fn as_str(self) -> &'static str {
        match self {
            ReferenceState::Reference => "reference",
            ReferenceState::Withdrawn => "withdrawn",
        }
    }
}

impl VignettingMapRecord {
    pub fn fits(&self, id: &VignettingMapId) -> bool {
        self.map.is_valid() && VignettingMapId::of(&self.map) == *id
    }
}

/// Lenient deserializer: invalid/mismatched-id rows are logged and skipped.
pub(crate) fn de_table<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<std::collections::BTreeMap<VignettingMapId, Arc<VignettingMapRecord>>, D::Error> {
    let raw = std::collections::BTreeMap::<String, serde_json::Value>::deserialize(d)?;
    let mut out = std::collections::BTreeMap::new();
    for (k, v) in raw {
        match read_row(&k, &v) {
            Some((id, r)) => {
                out.insert(id, Arc::new(r));
            }
            None => log::warn!("catalog: vignetting map {} is damaged and was left out", k.get(..8).unwrap_or(&k)),
        }
    }
    Ok(out)
}

pub(crate) fn read_row(key: &str, v: &serde_json::Value) -> Option<(VignettingMapId, VignettingMapRecord)> {
    let id = VignettingMapId::parse(key)?;
    let r: VignettingMapRecord = serde_json::from_value(v.clone()).ok()?;
    r.fits(&id).then_some((id, r))
}

fn ids_of(s: &DevelopSettings) -> Option<&VignettingMapId> {
    s.optics.vignetting_calibration.as_ref()
}

impl Photo {
    pub fn vignetting_map_ids(&self) -> impl Iterator<Item = &VignettingMapId> {
        std::iter::once(&self.develop)
            .chain(self.history.iter().map(|h| &h.settings))
            .chain(self.versions.iter().map(|v| &v.settings))
            .chain(self.import_look.iter())
            .chain(self.import_state.iter())
            .chain(self.before.iter())
            .filter_map(|s| ids_of(s))
    }
}

impl crate::Op {
    pub fn vignetting_map_ids(&self, out: &mut impl FnMut(&VignettingMapId)) {
        use crate::Op;
        let mut one = |s: &DevelopSettings| {
            if let Some(id) = ids_of(s) {
                out(id);
            }
        };
        match self {
            Op::AddPhoto { photo } => photo.vignetting_map_ids().for_each(&mut *out),
            Op::SetDevelop { settings, .. } => one(settings),
            Op::SetHistory { history, .. } => history.iter().for_each(|h| one(&h.settings)),
            Op::PushHistory { step, .. } => one(&step.settings),
            Op::SetVersions { versions, .. } => versions.iter().for_each(|v| one(&v.settings)),
            Op::SetBefore { before: Some(b), .. } => one(b),
            Op::Batch { ops } => ops.iter().for_each(|o| o.vignetting_map_ids(out)),
            _ => {}
        }
    }
}

pub fn reference_photo(cat: &Catalog, id: &VignettingMapId) -> Option<PhotoId> {
    reference_of(cat, cat.vignetting_map(id)?, None)
}

fn reference_of(cat: &Catalog, r: &VignettingMapRecord, by_sha: Option<&HashMap<String, Vec<PhotoId>>>) -> Option<PhotoId> {
    let sha = r.map.source.sha1.as_deref().filter(|s| !s.is_empty())?;
    let here = |p: &Photo| !p.deleted && p.sha1.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(sha));
    if let Some(p) = r.photo.and_then(|pid| cat.photo(pid)).filter(|p| here(p)) {
        return Some(p.id);
    }
    // Prefer master over virtual copies.
    let mut found: Vec<&Arc<Photo>> = match by_sha {
        Some(m) => m.get(&sha.to_ascii_lowercase()).into_iter().flatten().filter_map(|id| cat.photo(*id)).filter(|p| here(p)).collect(),
        None => cat.photos().filter(|p| here(p)).collect(),
    };
    found.sort_by_key(|p| (p.copy_of.is_some(), p.id));
    found.first().map(|p| p.id)
}

pub(crate) fn reference_of_record(cat: &Catalog, r: &VignettingMapRecord) -> Option<PhotoId> {
    reference_of(cat, r, None)
}

pub(crate) fn reference_states(cat: &Catalog) -> HashMap<PhotoId, ReferenceState> {
    let mut out = HashMap::new();
    if cat.vignetting_maps.is_empty() {
        return out;
    }
    let mut by_sha: HashMap<String, Vec<PhotoId>> = HashMap::new();
    for p in cat.photos() {
        if let Some(s) = p.sha1.as_deref().filter(|s| !s.is_empty()) {
            by_sha.entry(s.to_ascii_lowercase()).or_default().push(p.id);
        }
    }
    for r in cat.vignetting_maps.values() {
        if let Some(p) = reference_of(cat, r, Some(&by_sha)) {
            let state = if r.withdrawn { ReferenceState::Withdrawn } else { ReferenceState::Reference };
            let e = out.entry(p).or_insert(state);
            if state == ReferenceState::Reference {
                *e = state;
            }
        }
    }
    out
}

impl Catalog {
    pub fn vignetting_reference_state(&self, id: PhotoId) -> Option<ReferenceState> {
        self.vignetting_reference_states().get(&id).copied()
    }

    pub fn is_vignetting_reference(&self, id: PhotoId) -> bool {
        self.vignetting_reference_state(id) == Some(ReferenceState::Reference)
    }

    pub fn vignetting_reference_states(&self) -> &HashMap<PhotoId, ReferenceState> {
        self.index.vignetting_references.get_or_init(|| reference_states(self))
    }
}

#[cfg(test)]
#[path = "tests_vignetting_maps.rs"]
mod tests;
