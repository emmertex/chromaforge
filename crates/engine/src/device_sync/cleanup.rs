//! Photos the sharer removed: one listed here only as a thumbnail or preview leaves this catalogue once no collection
//! holds it (`docs/sync.md` ▸ A photo removed on the sharer). Its values stay in the replica ([`Replica::shelve`]).
//! In doubt, the photo stays.
//!
//! [`Replica::shelve`]: lcc_sync::Replica::shelve

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use lcc_catalog::{Photo, PhotoId, Source};
use lcc_sync::Depth;
use lcc_sync::clock::{Stamp, device_tag};
use lcc_sync::model::{Grant, Take};

use super::{Lib, catalog, record, store};
use crate::Session;

/// Photos taken out at once: a large removal goes over several ticks.
const AT_ONCE: usize = 5000;

/// What a look depends on: the catalogue, the replica, what devices have confirmed, the files travelling and the edit in progress.
pub(super) type Mark = (u64, u64, u64, usize, usize, Option<PhotoId>);

fn mark(s: &Session, lib: &Lib, moving: &HashSet<String>) -> Mark {
    let cursors = lib.replica.cursors.values();
    let (acked, resend) = cursors.fold((0u64, 0), |(a, r), c| (a.wrapping_add(c.acked), r + c.resend.len()));
    (s.catalog.revision, lib.replica.seq, acked, resend, moving.len(), s.interaction.as_ref().map(|i| i.photo))
}

/// The catalogue's photos (by key) that are in no collection any more because another device took them out, each with
/// the tag of the device that did so last. Only records are looked at, no photo and no file.
///
/// This device's own "not in a collection" records don't count as taking out: it fills that group by itself.
pub(super) fn removed_elsewhere(lib: &Lib) -> HashMap<String, u32> {
    let r = &lib.replica;
    let me = r.device.as_str();
    let tag = device_tag(me);
    let unfiled = format!("unfiled:{me}");
    let mut out = HashMap::new();
    for (id, members) in &r.members {
        // (a collection that is deleted, withdrawn or no longer taken says nothing about removals)
        let live = r.collection(id).is_some_and(|c| {
            !c.gone() && !c.is_immich() && c.grant.v != Grant::None && (c.owner == me || (r.in_group_with(&c.owner) && c.take_of(me) != Take::None))
        });
        if !live || *id == unfiled {
            continue;
        }
        // (few photos were ever taken out: only those are looked up in the other collections, as this is asked often)
        for (key, e) in members {
            if e.on.v || e.on.s.d == tag || out.contains_key(key) || !lib.keys.contains_key(key) {
                continue;
            }
            let records = || r.members.iter().filter_map(|(c, m)| Some((c, m.get(key)?)));
            if records().any(|(_, e)| e.on.v) {
                continue;
            }
            let last = records().filter(|(c, _)| **c != unfiled).map(|(_, e)| e.on.s).max().unwrap_or(Stamp::ZERO);
            if last.d != tag {
                out.insert(key.clone(), last.d);
            }
        }
    }
    out
}

/// Whether `p` is listed under `<library>/Synced/` and no file is there (a drive that can't say counts as there).
pub(super) fn without_original(lib: &Lib, p: &Photo) -> bool {
    let Source::File { path } = &p.source else { return false };
    let path = Path::new(path);
    path.starts_with(lib.dir.join("Synced")) && matches!(path.try_exists(), Ok(false))
}

/// Whether something done to photo `key` here has yet to reach the device that removed it, or a collection's owner.
fn unsent(lib: &Lib, key: &str, remover: u32) -> bool {
    let r = &lib.replica;
    let tag = device_tag(&r.device);
    if !r.photos.get(key).is_some_and(|e| e.fields.values().any(|f| f.s.d == tag && f.s.t > 0)) {
        return false;
    }
    let owners: HashSet<&str> =
        r.collections.iter().filter(|(id, _)| r.members.get(*id).is_some_and(|m| m.contains_key(key))).map(|(_, e)| e.c.owner.as_str()).collect();
    r.peers().iter().any(|p| (device_tag(p) == remover || owners.contains(p.as_str())) && r.owes(p, key))
}

/// Whether the catalogue says of `p` what the replica was last told: nothing set here is waiting to be looked at.
fn as_told(s: &Session, lib: &Lib, key: &str, p: &Photo) -> bool {
    let Some(e) = lib.replica.photos.get(key) else { return false };
    record::digests(p, &s.catalog).into_iter().all(|(name, d, default)| e.fields.get(name).map_or(default, |f| f.d == d))
}

/// The photos to take out now, and whether more are left for the next tick.
fn candidates(s: &Session, lib: &Lib, moving: &HashSet<String>) -> (Vec<(String, PhotoId)>, bool) {
    let r = &lib.replica;
    let tag = device_tag(&r.device);
    let editing = s.interaction.as_ref().map(|i| i.photo);
    let mut found: Vec<(PhotoId, String, u32)> = removed_elsewhere(lib)
        .into_iter()
        .filter_map(|(key, remover)| {
            let id = *lib.keys.get(&key)?;
            let p = s.catalog.photo(id)?;
            let entry = r.photos.get(&key).filter(|e| e.ghost.is_none())?;
            // (put into Recently Deleted by the person here)
            let binned = p.deleted && entry.fields.get("deleted").is_none_or(|f| f.s.d == tag);
            // (its original was here: a drive that is away for now, or a file lost, which is for the person to see)
            let used = entry.have >= Depth::Full
                || binned
                || p.local
                || p.copy_of.is_some()
                || p.companion_jpeg.is_some()
                || p.versions.iter().any(|v| !v.auto)
                || crate::remote::is_link_only(p)
                || editing == Some(id)
                || moving.contains(&key)
                || !s.catalog.copies_of(id).is_empty()
                || s.catalog.stack_of(id).is_some()
                || s.catalog.remote_of(id).next().is_some();
            (!used).then_some((id, key, remover))
        })
        .collect();
    if found.is_empty() {
        return (Vec::new(), false);
    }
    found.sort();
    // (a collection of this device's own, the Quick Collection among them)
    let in_album: HashSet<PhotoId> = s.catalog.albums().filter(|a| a.smart.is_none()).flat_map(|a| a.photos.iter().copied()).collect();
    // (an undo or redo step that names a photo would fail once it is gone, and block the steps before it)
    let mut in_history = HashSet::new();
    for e in s.undo.iter().chain(&s.redo) {
        for op in std::iter::once(&e.op).chain(&e.retry_inverse) {
            op.photo_ids(&mut |id| {
                in_history.insert(id);
            });
        }
    }
    let mut out = Vec::new();
    for (id, key, remover) in found {
        let ready = !in_album.contains(&id)
            && !in_history.contains(&id)
            && !unsent(lib, &key, remover)
            && s.catalog.photo(id).is_some_and(|p| without_original(lib, p) && as_told(s, lib, &key, p));
        if !ready {
            continue;
        }
        if out.len() == AT_ONCE {
            return (out, true);
        }
        out.push((key, id));
    }
    (out, false)
}

/// The thumbnail and smart preview files kept of `photos`, by the name they share with photos of the same bytes.
fn kept_files(s: &Session, photos: &[(String, PhotoId)]) -> BTreeMap<String, Vec<PathBuf>> {
    let dirs = [s.media.thumb_dir.as_deref(), s.media.smart_dir.as_deref()];
    photos
        .iter()
        .filter_map(|(_, id)| s.catalog.photo(*id))
        .map(|p| (crate::smart::file_name(p), dirs.iter().flatten().map(|d| crate::smart::sharded_file_path(d, p)).collect()))
        .collect()
}

/// Takes out of the catalogue what the sharer removed. Called after the catalogue's changes were looked at
/// ([`catalog::scan`]); `moving`: the photos whose files travel right now.
pub(super) fn run(s: &mut Session, lib: &mut Lib, moving: &HashSet<String>) -> usize {
    let in_group = lib.replica.group.as_ref().is_some_and(|g| g.has(&lib.replica.device));
    if !in_group || lib.revision != Some(s.catalog.revision) || lib.saved.failed || lib.saved.off || s.backup_running() {
        return 0;
    }
    let now = mark(s, lib, moving);
    if lib.cleaned == Some(now) {
        return 0;
    }
    let (photos, more) = candidates(s, lib, moving);
    if photos.is_empty() {
        lib.cleaned = Some(now);
        return 0;
    }
    let ids: Vec<PhotoId> = photos.iter().map(|(_, id)| *id).collect();
    let gone: HashSet<PhotoId> = ids.iter().copied().collect();
    let selected = s.selection.ids.iter().chain(&s.selection.active).any(|id| gone.contains(id));
    let view = if selected { s.visible_cloned() } else { Vec::new() };
    let mut files = kept_files(s, &photos);
    let done = store::change(s, lib, |s, lib| {
        let records: Vec<_> = photos.iter().filter_map(|(key, id)| Some((key, catalog::photo_record(s, lib, key, s.catalog.photo(*id)?)))).collect();
        let op = s.catalog.delete_photos_permanently_ops(&ids);
        s.apply_system(op).map_err(|e| e.to_string())?;
        for (key, (info, values)) in records {
            lib.replica.shelve(key, info, values);
        }
        Ok(())
    });
    if let Err(why) = done {
        log::warn!("sync: photos removed on another device stay for now: {why}");
        return 0;
    }
    for (key, id) in &photos {
        lib.keys.remove(key);
        lib.ids.remove(id);
        lib.wanting.remove(key);
        lib.planned_ids.remove(id);
        lib.kept.dirty |= lib.kept.entries.remove(key).is_some();
        s.media.forget(*id);
    }
    lib.opened.retain(|k| lib.keys.contains_key(k));
    lib.generation = lib.generation.wrapping_add(1);
    if selected {
        crate::cmd::library::select_after_deletion(s, &view);
    }
    if s.device_sync.viewing.is_some_and(|(id, _)| gone.contains(&id)) {
        s.device_sync.viewing = None;
    }
    // (only now that the change is on disk, and never a file another photo of the same bytes uses)
    for p in s.catalog.photos() {
        if files.is_empty() {
            break;
        }
        files.remove(&crate::smart::file_name(p));
    }
    for file in files.values().flatten() {
        match std::fs::remove_file(file) {
            Ok(()) => s.media.availability.removed(&file.to_string_lossy()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("sync: couldn't remove {}: {e}", file.display()),
        }
    }
    log::info!("sync: {} photos removed on another device taken out of the catalogue", photos.len());
    lib.cleaned = (!more).then(|| mark(s, lib, moving));
    photos.len()
}
