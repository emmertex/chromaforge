//! Where each photo of a published collection stands.

use std::collections::BTreeSet;

use lcc_catalog::{AlbumId, Catalog, Photo, PhotoId, RemoteIdentity};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PhotoState {
    New,
    /// Published, changed since (develop settings or metadata).
    Modified,
    Published,
    /// Published, then taken out of the collection (or deleted): to remove from the service.
    ToRemove,
}

/// A collection's photos by state (each list in collection order; `to_remove` by photo id).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub new: Vec<PhotoId>,
    pub modified: Vec<PhotoId>,
    pub published: Vec<PhotoId>,
    pub to_remove: Vec<PhotoId>,
}

impl Status {
    pub fn pending(&self) -> usize {
        self.new.len() + self.modified.len() + self.to_remove.len()
    }
    pub fn state_of(&self, id: PhotoId) -> Option<PhotoState> {
        [
            (&self.new, PhotoState::New),
            (&self.modified, PhotoState::Modified),
            (&self.published, PhotoState::Published),
            (&self.to_remove, PhotoState::ToRemove),
        ]
        .into_iter()
        .find(|(l, _)| l.contains(&id))
        .map(|(_, s)| s)
    }
}

/// The `account_id` of a collection's remote links.
pub fn account_id(service: &str, album: AlbumId) -> String {
    format!("{service}/{}", album.0)
}

/// What a re-publish depends on: the develop settings and the metadata a render carries (rating,
/// flag, label, title, caption, keywords, …). Hex SHA-1 of their JSON.
pub fn fingerprint(p: &Photo) -> String {
    let v = serde_json::json!({
        "develop": &*p.develop,
        "meta": &p.meta,
        "rating": p.rating,
        "flag": p.flag,
        "label": p.label,
        "captured": p.captured,
        "file": p.file_name,
    });
    let bytes = serde_json::to_vec(&v).unwrap_or_default();
    lcc_hash::sha1_bytes(&bytes).to_hex()
}

pub fn links<'a>(cat: &'a Catalog, service: &str, album: AlbumId) -> impl Iterator<Item = &'a RemoteIdentity> {
    let acct = account_id(service, album);
    cat.remote_links().iter().filter(move |r| r.service == crate::SERVICE && r.account_id == acct)
}

/// Sort a collection's photos by publish state. A collection whose album is gone has only photos
/// to remove. A smart collection's photos are the ones its rules match now.
pub fn status(cat: &Catalog, service: &str, album: AlbumId) -> Status {
    status_with(cat, service, album, false, &mut |p: &Photo| fingerprint(p))
}

/// [`status`] with the photos' fingerprints from `fingerprint_of` (a caller that keeps them between counts: a
/// fingerprint is a hash of the photo's whole develop settings, the larger part of a count's time).
///
/// `stack_tops_only`: a photo under the top of its stack is left out of the collection while that top is in it too
/// (and not deleted), so it is never sent, and one already sent is to remove.
pub fn status_with(cat: &Catalog, service: &str, album: AlbumId, stack_tops_only: bool, fingerprint_of: &mut dyn FnMut(&Photo) -> String) -> Status {
    let acct = account_id(service, album);
    let mut st = Status::default();
    let members: Vec<PhotoId> = cat.album_photos(album);
    let tops_in: BTreeSet<PhotoId> =
        if stack_tops_only { members.iter().copied().filter(|id| cat.photo(*id).is_some_and(|p| !p.deleted)).collect() } else { BTreeSet::new() };
    let mut seen = BTreeSet::new();
    for id in members {
        if stack_tops_only
            && let Some(top) = cat.stack_of(id).and_then(|s| s.top())
            && top != id
            && tops_in.contains(&top)
        {
            continue;
        }
        if !seen.insert(id) {
            continue;
        }
        let Some(p) = cat.photo(id) else { continue };
        let link = cat.remote_links().get(&(id, crate::SERVICE.to_string(), acct.clone()));
        match (p.deleted, link) {
            (true, Some(_)) => st.to_remove.push(id),
            (true, None) => {}
            (false, None) => st.new.push(id),
            (false, Some(l)) if l.remote_checksum.as_deref() == Some(fingerprint_of(p).as_str()) => st.published.push(id),
            (false, Some(_)) => st.modified.push(id),
        }
    }
    for l in links(cat, service, album) {
        if !seen.contains(&l.photo_id) {
            st.to_remove.push(l.photo_id);
        }
    }
    st
}
