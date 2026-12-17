//! Remote asset identity links (one per `(photo, service, account)`), indexed bidirectionally.
//! Mutated via `Op::SetRemote`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::PhotoId;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncState {
    #[default]
    Synced,
    LocalChanged,
    RemoteChanged,
    Conflict,
    RemoteMissing,
    /// Matched by name/time/size without checksum; needs user confirmation.
    Probable,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteIdentity {
    pub photo_id: PhotoId,
    pub service: String,
    pub account_id: String,
    pub remote_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_checksum: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<String>,
    #[serde(default)]
    pub sync_state: SyncState,
}

pub const PUBLISH_SERVICE: &str = "publish";
pub type RemoteKey = (PhotoId, String, String);

impl RemoteIdentity {
    pub fn key(&self) -> RemoteKey {
        (self.photo_id, self.service.clone(), self.account_id.clone())
    }
    fn reverse_key(&self) -> (String, String, String) {
        (self.service.clone(), self.account_id.clone(), self.remote_id.clone())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RemoteTable {
    by_photo: BTreeMap<RemoteKey, RemoteIdentity>,
    by_remote: BTreeMap<(String, String, String), PhotoId>,
}

impl RemoteTable {
    /// Returns `"linked"`, `"probable"`, or `"none"`.
    pub fn link_state(&self, id: PhotoId, service: &str) -> &'static str {
        let mut probable = false;
        for r in self.of_photo(id).filter(|r| r.service == service) {
            if r.sync_state == SyncState::Probable {
                probable = true;
            } else {
                return "linked";
            }
        }
        if probable { "probable" } else { "none" }
    }

    pub fn is_empty(&self) -> bool {
        self.by_photo.is_empty()
    }
    pub fn len(&self) -> usize {
        self.by_photo.len()
    }
    pub fn iter(&self) -> impl Iterator<Item = &RemoteIdentity> {
        self.by_photo.values()
    }
    pub fn get(&self, key: &RemoteKey) -> Option<&RemoteIdentity> {
        self.by_photo.get(key)
    }
    pub fn of_photo(&self, id: PhotoId) -> impl Iterator<Item = &RemoteIdentity> {
        let lo = (id, String::new(), String::new());
        self.by_photo.range(lo..).take_while(move |(k, _)| k.0 == id).map(|(_, v)| v)
    }
    pub fn photo_of(&self, service: &str, account_id: &str, remote_id: &str) -> Option<PhotoId> {
        self.by_remote.get(&(service.to_string(), account_id.to_string(), remote_id.to_string())).copied()
    }
    /// Rejects if `remote_id` is already linked to a different photo.
    pub(crate) fn upsert(&mut self, r: RemoteIdentity) -> std::result::Result<Option<RemoteIdentity>, String> {
        if let Some(other) = self.by_remote.get(&r.reverse_key())
            && *other != r.photo_id
        {
            return Err(format!("{} asset {} is already linked to photo {}", r.service, r.remote_id, other.0));
        }
        let old = self.by_photo.insert(r.key(), r.clone());
        if let Some(o) = &old {
            self.by_remote.remove(&o.reverse_key());
        }
        self.by_remote.insert(r.reverse_key(), r.photo_id);
        Ok(old)
    }
    pub(crate) fn remove(&mut self, key: &RemoteKey) -> Option<RemoteIdentity> {
        let old = self.by_photo.remove(key)?;
        self.by_remote.remove(&old.reverse_key());
        Some(old)
    }
    pub fn keys_of(&self, id: PhotoId) -> Vec<RemoteKey> {
        self.of_photo(id).map(RemoteIdentity::key).collect()
    }
}

impl FromIterator<RemoteIdentity> for RemoteTable {
    fn from_iter<I: IntoIterator<Item = RemoteIdentity>>(it: I) -> Self {
        let mut t = RemoteTable::default();
        for r in it {
            // First link wins on duplicate remote_id.
            let _ = t.upsert(r);
        }
        t
    }
}

impl Serialize for RemoteTable {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.collect_seq(self.by_photo.values())
    }
}

impl<'de> Deserialize<'de> for RemoteTable {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        Ok(Vec::<RemoteIdentity>::deserialize(d)?.into_iter().collect())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewEntry {
    /// Long edge in px; 0 = none.
    pub size: u32,
    #[serde(default)]
    pub one_to_one: bool,
    pub settings_hash: u64,
    pub built_at: String,
}
