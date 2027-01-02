//! The catalogue's side of sync: what changed here is told to the replica ([`scan`]), and what
//! other devices changed is written into the catalogue ([`apply`], [`reconcile`]).
//!
//! The catalogue leads for what this device owns or may add to; the replica leads for the rest.
//! A shared collection of the catalogue is compared with how it looked the last time
//! (`Lib::base`), so a photo another device added that isn't in the catalogue's collection yet is
//! never mistaken for one that was taken out here.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lcc_catalog::{Album, AlbumId, Op, Photo, PhotoId, Source};
use lcc_sync::Merge;
use lcc_sync::clock::{Lww, device_tag};
use lcc_sync::model::{Collection, CollectionKind, Grant, Mode, Take};
use lcc_sync::pill::Depth;
use lcc_sync::proto::{Batch, MAX_ITEMS};
use lcc_sync::replica::{Item, Outgoing, Ref};
use serde_json::{Value, json};

use super::{Arrived, Here, Lib, Want, now_ms, record};
use crate::Session;

/// How often the photos in no collection are worked out again.
const UNFILED_EVERY: Duration = Duration::from_secs(5);
/// A batch stays under this size (frames carry up to 64 MiB).
const MAX_BATCH_BYTES: usize = 24 << 20;
/// Thumbnails asked of a device in one turn (the turn ends sooner when they take long, [`super::wire`]); before the
/// next turn both sides tell each other what changed.
const WANTS: usize = 512;
/// Larger files (smart previews, originals) asked in one turn.
const BIG_WANTS: usize = 24;
/// How long a device that said it lacks a file isn't asked for it again.
pub(super) const ASK_AGAIN: Duration = Duration::from_secs(600);

/// In a photo's facts as they are sent: the key it had before the one it is sent under, when its content hash no longer
/// says so. (An older build passes over it.)
const WAS: &str = "was";

fn plain(a: &Album) -> bool {
    a.smart.is_none() && !a.quick
}

/// The catalogue's photos by key (and back), and the content-hash keys other devices may still
/// use for photos known here by SHA-1. A photo the replica still knows by its content hash moves
/// to its SHA-1 key (catalogues synced before photos were keyed by SHA-1, and photos hashed while
/// the catalogue was closed).
pub(super) fn index(s: &Session, lib: &mut Lib) {
    index_photos(&s.catalog, lib);
}

pub(super) fn index_photos(cat: &lcc_catalog::Catalog, lib: &mut Lib) {
    #[cfg(test)]
    {
        lib.walks.index += 1;
    }
    lib.album_sig.clear();
    lib.keys.clear();
    lib.ids.clear();
    lib.alias.clear();
    lib.hints.clear();
    for p in cat.photos() {
        if let Some(k) = record::key_of(p, cat)
            && !lib.keys.contains_key(&k)
        {
            if let Some(old) = record::content_key(p).filter(|c| *c != k) {
                lib.alias.insert(old.to_string(), k.clone());
                lib.replica.rekey(old, &k);
            }
            // (its content hash may have changed since the photo moved to this key)
            if let Some(was) = lib.replica.photos.get(&k).and_then(|e| e.was.clone()) {
                lib.alias.insert(was, k.clone());
            }
            lib.keys.insert(k.clone(), p.id);
            lib.ids.insert(p.id, k);
        }
    }
    lib.wanting = wanted_now(lib);
}

fn reindex(cat: &lcc_catalog::Catalog, lib: &mut Lib, id: PhotoId) {
    let p = cat.photo(id);
    let key = p.and_then(|p| record::key_of(p, cat));
    let old = lib.ids.get(&id).cloned();
    if old == key {
        return;
    }
    // a photo got (or lost) its key: every collection's photos are looked at afresh
    lib.album_sig.clear();
    if let Some(o) = &old {
        // (another device's claim about it is settled by the hash made here)
        lib.hints.retain(|_, v| v != o);
        lib.ids.remove(&id);
        if lib.keys.get(o) == Some(&id) {
            lib.keys.remove(o);
        }
    }
    if let Some(k) = key
        && !lib.keys.contains_key(&k)
    {
        // its original's SHA-1 became known: what the replica holds under the old key moves; so it does
        // back when the SHA-1 is gone again (an undone Relink or Vignetting Calibration), or the replica's
        // entry and album memberships would stay under a key no photo here has
        let lost_sha1 = p.is_some_and(|p| p.sha1.is_none()) && !k.starts_with(record::SHA1_KEY);
        if let Some(o) = old.as_deref().filter(|o| !o.starts_with(record::SHA1_KEY) || lost_sha1) {
            lib.replica.rekey(o, &k);
            lib.alias.insert(o.to_string(), k.clone());
        }
        if let Some(c) = p.and_then(|p| record::content_key(p)).filter(|c| *c != k) {
            lib.alias.insert(c.to_string(), k.clone());
        }
        lib.keys.insert(k.clone(), id);
        lib.ids.insert(id, k);
    }
}

/// The key this catalogue uses for a key another device sent (it may still name the photo by
/// its content hash, which is known here by SHA-1).
pub(super) fn local_key<'a>(lib: &'a Lib, key: &'a str) -> &'a str {
    if lib.keys.contains_key(key) {
        return key;
    }
    lib.alias.get(key).or_else(|| lib.hints.get(key)).map_or(key, String::as_str)
}

/// The key to merge an item another device sent under. Beyond [`local_key`]: a photo sent under
/// its SHA-1 key whose content hash names a photo here that isn't hashed yet is merged under
/// that photo's key for now, and the photo is hashed next (`remote::State::sha1_first`). The
/// other device's SHA-1 is only a hint: the key moves when this device's own hash is done, and
/// only to what it computed (a wrong claim leaves the photo as it is). A photo only told of, or listed
/// here without its original (nothing here to hash), moves to the key the other device uses. The other
/// device may have written metadata into the file since: then `info` also says what the photo's key
/// was before (`was`, see [`prepare`]).
fn incoming_key(s: &mut Session, lib: &mut Lib, key: &str, info: &Value) -> String {
    let k = local_key(lib, key).to_string();
    if k != key || lib.keys.contains_key(&k) || lib.replica.photos.contains_key(&k) {
        return k;
    }
    let Some(sha1) = record::sha1_of_key(key) else { return k };
    let names = ["content_hash", WAS].into_iter().filter_map(|field| info.get(field).and_then(Value::as_str));
    for h in names.filter(|h| *h != key && h.len() <= 128) {
        if let Some(id) = lib.keys.get(h).copied() {
            let unhashed = s.catalog.photo(id).is_some_and(|p| p.sha1.is_none() && record::content_key(p) == Some(h));
            if !unhashed {
                continue;
            }
            let without_file = lib.replica.photos.get(h).is_some_and(|e| e.ghost.is_none() && e.have < Depth::Full);
            if without_file && s.apply_system(Op::SetSha1 { id, sha1: Some(sha1.clone()) }).is_ok() {
                reindex(&s.catalog, lib, id);
                crate::cmd::convert::queue_link_check(s, &[id]);
                return lib.ids.get(&id).cloned().unwrap_or(k);
            }
            lib.hints.insert(key.to_string(), h.to_string());
            #[cfg(not(target_arch = "wasm32"))]
            {
                s.remote.sha1_first.insert(id);
                s.remote.sha1_idle_at = None;
            }
            return h.to_string();
        } else if lib.replica.photos.contains_key(h) {
            lib.replica.rekey(h, key);
            lib.alias.insert(h.to_string(), key.to_string());
            break;
        }
    }
    k
}

/// Keeps what photo `key` was called before it had this key, as another device's facts about it (`info`) say, or else the
/// content hash it has here: its file can change here too, and with it the hash. A device that still lists the photo
/// under that name is understood by it, and is told of it by this device as well, whichever it hears from first.
pub(super) fn keep_was(s: &Session, lib: &mut Lib, key: &str, info: &Value) {
    if record::sha1_of_key(key).is_none() {
        return;
    }
    let content = lib.keys.get(key).and_then(|id| s.catalog.photo(*id)).and_then(|p| record::content_key(p));
    let known = lib.replica.photos.get(key).and_then(|e| e.was.as_deref());
    let told = info.get(WAS).and_then(Value::as_str).filter(|h| record::ok_content_key(h));
    let was = match (known, told) {
        (None, told) => told.or(content),
        // (the content hash the photo has says nothing its record doesn't)
        (Some(k), Some(_)) if Some(k) == content => told,
        _ => None,
    };
    // (the name of another photo here stays that photo's)
    let Some(was) = was.filter(|w| !lib.keys.contains_key(*w) && !lib.replica.photos.contains_key(*w)).map(str::to_string) else { return };
    if !lib.replica.photos.contains_key(key) {
        return;
    }
    lib.replica.set_was(key, &was);
    lib.alias.entry(was).or_insert_with(|| key.to_string());
}

/// The photos this device should hold more of than it does. Gone through collection by collection, not photo by
/// photo: asking each of a large library's photos which collections hold it costs many times as much.
fn wanted_now(lib: &Lib) -> BTreeSet<String> {
    let r = &lib.replica;
    let short = |key: &str, wanted: Depth| lib.keys.contains_key(key) && r.photos.get(key).is_some_and(|e| e.ghost.is_none() && e.have < wanted);
    let mut out = BTreeSet::new();
    for (id, e) in &r.collections {
        let wanted = e.c.depth_for(&r.device);
        if wanted == Depth::None {
            continue;
        }
        out.extend(r.members_of(id).filter(|k| short(k, wanted)).cloned());
    }
    // (an opened photo is wanted at a preview at least: `Lib::depth_wanted`)
    out.extend(lib.opened.iter().filter(|k| short(k, Depth::Preview)).cloned());
    out
}

fn in_group(lib: &Lib) -> Option<Mode> {
    let r = &lib.replica;
    r.group.as_ref().filter(|g| g.has(&r.device)).map(|g| g.mode)
}

/// Photos of the catalogue that can't sync yet: not hashed, or a second import of the same bytes.
pub(super) fn unkeyed(s: &Session) -> usize {
    s.catalog.photos().filter(|p| !p.deleted && p.copy_of.is_none() && record::key_of(p, &s.catalog).is_none()).count()
}

/// New collections of the catalogue the person hasn't said how to share.
pub(super) fn undecided(s: &Session, lib: &Lib) -> Vec<Value> {
    if in_group(lib).is_none() {
        return Vec::new();
    }
    s.catalog
        .albums()
        .filter(|a| plain(a) && !a.folder && !lib.replica.asked.contains(&a.id.0))
        .map(|a| json!({"album": a.id.0, "name": a.name}))
        .take(50)
        .collect()
}

/// Makes the catalogue's collection `album` a shared one (not allowed to anyone yet).
pub(super) fn register(cat: &lcc_catalog::Catalog, lib: &mut Lib, album: AlbumId) -> Result<String, String> {
    if let Some(id) = lib.replica.collection_of_album(album.0) {
        return Ok(id.to_string());
    }
    let a = cat.album(album).ok_or("no such collection")?;
    if !plain(a) {
        return Err("smart collections and the Quick Collection don't sync".into());
    }
    let id = lcc_peer::identity::random_id().map_err(|e| e.to_string())?;
    let kind = if a.folder { CollectionKind::Set } else { CollectionKind::Album };
    let parent = a.parent.and_then(|p| lib.replica.collection_of_album(p.0).map(str::to_string));
    lib.replica.add_collection(&id, kind, &a.name, parent, Grant::None, Some(album.0), now_ms());
    Ok(id)
}

/// A group was started or joined. Sharing the whole catalogue lists every collection on every
/// device (allowed to none until the person says); sharing collections only lists nothing yet.
/// Either way the collections there are now count as asked about: the list in Settings shows them.
pub(super) fn register_all(s: &Session, lib: &mut Lib) {
    let Some(mode) = in_group(lib) else { return };
    let mut albums: Vec<&Album> = s.catalog.albums().filter(|a| plain(a)).collect();
    // sets first, so a collection finds its set
    albums.sort_by_key(|a| (!a.folder, a.id));
    for a in albums {
        lib.replica.asked.insert(a.id.0);
        if mode == Mode::Catalogue {
            let _ = register(&s.catalog, lib, a.id);
        }
    }
}

/// Whether the collections `key` is in are all other devices': (none of this device's own holds it and one of theirs
/// does, one of those is taken here). An Immich album is no device's.
fn others_only(lib: &Lib, key: &str) -> (bool, bool) {
    let me = lib.replica.device.as_str();
    let (mut own, mut others, mut taken) = (false, false, false);
    for c in lib.replica.collections_of(key) {
        if c.owner == me || c.is_immich() {
            own = true;
        } else {
            others = true;
            taken |= !c.gone() && c.take_of(me) != Take::None;
        }
    }
    (others && !own, taken && !own)
}

/// Whether another device put `key` into a collection (a membership's stamp says which device made it).
fn brought(lib: &Lib, key: &str) -> bool {
    let me = device_tag(&lib.replica.device);
    lib.replica.members.values().any(|m| m.get(key).is_some_and(|e| e.on.v && e.on.s.d != me))
}

/// Whether the file of `p` is this device's own, not one sync brought (under `<library>/Synced/`).
fn own_copy(lib: &Lib, p: &Photo) -> bool {
    !matches!(&p.source, Source::File { path } if Path::new(path).starts_with(lib.dir.join("Synced")))
}

/// The fields of a photo held here, as the replica is told of them. A copy of this device's own that isn't deleted says
/// so from its first entry, so that no deletion made before reaches it; one sync brought doesn't: a deletion must.
fn held_digests(lib: &Lib, p: &Photo, cat: &lcc_catalog::Catalog) -> Vec<(&'static str, u64, bool)> {
    let mut fields = record::digests(p, cat);
    if own_copy(lib, p) {
        for f in fields.iter_mut().filter(|f| f.0 == "deleted") {
            f.2 = false;
        }
    }
    fields
}

/// Brings a photo held here into the replica. One that another device brings (into whosever collection, or `told`:
/// sending its details) meets that device's for the first time ([`meet`]). `false`: the catalogue couldn't take it, and
/// it is to be tried again.
fn enter(s: &mut Session, lib: &mut Lib, key: &str, told: bool, now: u64) -> bool {
    let Some(id) = lib.keys.get(key).copied() else { return true };
    // (first: a removal undone here has its entry, and is no stray)
    bring_back(lib, key, id);
    if lib.replica.photos.contains_key(key) || (!told && stray(&s.catalog, lib, key)) {
        return true;
    }
    let (others, taken) = others_only(lib, key);
    if taken || (!others && (told || brought(lib, key))) {
        return meet(s, lib, id, key);
    }
    // (in another device's collection that isn't taken here: nothing to enter until it is)
    lib.dirty |= scan_photo(&s.catalog, lib, key, now);
    true
}

/// The first meeting of a photo held here with another device's (`docs/sync.md` ▸ A photo both devices had): what is
/// set here is entered so that it counts only where the other device has nothing. A photo of this device's own that is
/// deleted is listed again, so that no deletion goes to the other device.
fn meet(s: &mut Session, lib: &mut Lib, id: PhotoId, key: &str) -> bool {
    if s.catalog.photo(id).is_some_and(|p| p.deleted && own_copy(lib, p)) && s.apply_system(Op::SetDeleted { id, deleted: false }).is_err() {
        return false;
    }
    let Some(p) = s.catalog.photo(id) else { return true };
    let have = if crate::remote::is_link_only(p) { Depth::Preview } else { Depth::Full };
    let fields = held_digests(lib, p, &s.catalog);
    lib.replica.first_meeting(key, &fields, have);
    lib.dirty = true;
    true
}

/// Takes the fields another device sent of photo `id` ([`lcc_sync::Replica::merge_field`]).
#[allow(clippy::too_many_arguments)]
fn take_fields<'a>(
    s: &mut Session,
    lib: &mut Lib,
    key: &str,
    id: PhotoId,
    fields: impl Iterator<Item = (&'a String, &'a Lww<Value>)>,
    from: &str,
    from_name: &str,
    now: u64,
) {
    for (name, lww) in fields.take(32) {
        if !record::FIELDS.contains(&name.as_str()) {
            continue;
        }
        let Some((mine, own)) = s.catalog.photo(id).and_then(|p| Some((record::value(p, &s.catalog, name)?.0, own_copy(lib, p)))) else {
            continue;
        };
        let (value, new) = match lib.replica.merge_field(key, name, lww, Some(&mine), own, from) {
            Merge::Keep => continue,
            Merge::Take(v) => (v, false),
            Merge::New(v) => (v, true),
        };
        if name == "develop"
            && (lib.replica.first_word_at_stake(key, name, lww.s) || lib.replica.owes(from, key))
            && lcc_sync::digest(&mine) != lcc_sync::digest(&value)
        {
            record::keep_version(s, id, from_name);
        }
        if let Err(e) = record::apply(s, id, name, &value) {
            // this field stays as it is here (and is not confirmed as taken over)
            log::warn!("sync: {e}");
            continue;
        }
        let d = s.catalog.photo(id).map_or(0, |p| record::digest(p, &s.catalog, name));
        if new {
            lib.replica.new_field(key, name, d, lww.s, now);
        } else {
            lib.replica.accept_field(key, name, d, lww.s, from, now);
        }
    }
}

/// Whether `key` is a photo a received batch brought that the replica doesn't know: listed under `Synced/`, without a
/// file. (A batch of over 4 MB is several records in the catalogue's log, and a kill can leave only some.) It is left
/// alone until the sender's next batch names it: as a photo of this device's own, its values would beat the sender's.
fn stray(cat: &lcc_catalog::Catalog, lib: &Lib, key: &str) -> bool {
    !lib.replica.photos.contains_key(key)
        && lib.keys.get(key).and_then(|id| cat.photo(*id)).is_some_and(|p| match &p.source {
            Source::File { path } => std::path::Path::new(path).starts_with(lib.dir.join("Synced")) && !std::path::Path::new(path).exists(),
            _ => false,
        })
}

/// The removal of photo `id` was undone: its replica entry is put back as it was.
fn bring_back(lib: &mut Lib, key: &str, id: PhotoId) -> bool {
    if lib.removed.get(&id).is_none_or(|(k, _)| k != key) {
        return false;
    }
    let Some((_, entry)) = lib.removed.remove(&id) else { return false };
    lib.replica.restore_photo(key, entry);
    lib.dirty = true;
    true
}

/// Forgets the replica's entries of photos that are no longer in the catalogue, so that a photo imported again is
/// newly met and its blank values don't replace another device's (`docs/sync.md` ▸ A photo removed and imported
/// again). `gone`: the photos removed since the last look, each with its key; their entries are kept in memory, for
/// an undo. A removal this session didn't see is found by the key alone.
fn forget_removed(cat: &lcc_catalog::Catalog, lib: &mut Lib, gone: Vec<(PhotoId, String)>) {
    for (id, key) in gone {
        if lib.replica.photos.get(&key).is_some_and(|e| e.ghost.is_none())
            && cat.photo(id).is_none()
            && let Some(entry) = lib.replica.forget_photo(&key)
        {
            lib.removed.insert(id, (key, entry));
            lib.dirty = true;
        }
    }
    let lost: Vec<String> =
        lib.replica.photos.iter().filter(|(k, e)| e.ghost.is_none() && !lib.keys.contains_key(*k)).map(|(k, _)| k.clone()).collect();
    for key in lost {
        lib.replica.forget_photo(&key);
        lib.dirty = true;
    }
}

/// What this device holds of a photo the replica says it holds `have` of, going by where its file is: a photo device
/// sync listed under `<library>/Synced/` gets its original by an import too, which points it at a file elsewhere. An
/// undo of that import points it back at no file, and what was held before ([`Lib::imported`]) is held again. Any other
/// original gone from `Synced/` is one that was here and is lost: it stays [`Depth::Full`], and is marked as missing.
fn original_here(lib: &mut Lib, id: PhotoId, p: &Photo, have: Depth) -> Depth {
    let Source::File { path } = &p.source else { return have };
    let synced = Path::new(path).starts_with(lib.dir.join("Synced"));
    // (the file is looked at only where the answer can change: a phone's thumbnails are all under `Synced/`)
    match (synced, have == Depth::Full) {
        (false, false) if Path::new(path).is_file() => {
            lib.imported.insert(id, have);
            Depth::Full
        }
        (true, true) if !Path::new(path).exists() => lib.imported.remove(&id).unwrap_or(have),
        _ => have,
    }
}

fn scan_photo(cat: &lcc_catalog::Catalog, lib: &mut Lib, key: &str, now: u64) -> bool {
    let Some(&id) = lib.keys.get(key) else { return false };
    if lib.replica.photos.get(key).is_some_and(|e| e.ghost.is_some()) {
        // told of before it was imported here: `reconcile` joins the two
        return false;
    }
    let back = bring_back(lib, key, id);
    if stray(cat, lib, key) {
        return back;
    }
    let Some(p) = cat.photo(id) else { return back };
    let known = lib.replica.photos.get(key);
    if known.is_none() && others_only(lib, key).0 {
        // the first meeting is `enter`'s, which may have to change the catalogue
        return false;
    }
    // a photo imported here holds its original (a link-only one, Immich's preview)
    let known = lib.replica.photos.get(key).map(|e| e.have);
    let link_only = crate::remote::is_link_only(p);
    let have = if link_only { Depth::Preview } else { known.map_or(Depth::Full, |have| original_here(lib, id, p, have)) };
    if have == Depth::Full && known.is_some_and(|have| have < Depth::Full) {
        // (an import may just have given a waiting photo its original: it isn't asked for any more)
        lib.wanting.remove(key);
        lib.dirty = true;
    }
    let fields = held_digests(lib, p, cat);
    if known.is_none() && lib.replica.was_listed(key) {
        // here before, removed and imported again: what it holds counts as at a first meeting
        lib.replica.first_meeting(key, &fields, have);
        return true;
    }
    lib.replica.local_photo(key, &fields, have, now) || back
}

/// Compares one shared collection's photos with how they were, and tells the replica.
fn scan_members(cat: &lcc_catalog::Catalog, lib: &mut Lib, id: &str, cur: BTreeSet<String>, now: u64) -> bool {
    let me = lib.replica.device.clone();
    let may_add = lib.replica.collection(id).is_some_and(|c| c.may_add(&me));
    let mut changed = false;
    if may_add {
        let (adds, removes): (Vec<String>, Vec<String>) = match lib.base.get(id) {
            Some(b) => (cur.difference(b).cloned().collect(), b.difference(&cur).cloned().collect()),
            // first look since the catalogue was opened: what is here and not known is new
            None => {
                let known: BTreeSet<&String> = lib.replica.members_of(id).collect();
                (cur.iter().filter(|k| !known.contains(k)).cloned().collect(), Vec::new())
            }
        };
        let immich = lib.replica.collection(id).is_some_and(|c| c.is_immich());
        for k in adds {
            if let Some(id) = lib.keys.get(&k).copied() {
                changed |= bring_back(lib, &k, id);
            }
            if stray(cat, lib, &k) {
                continue;
            }
            changed |= scan_photo(cat, lib, &k, now);
            changed |= lib.replica.set_member(id, &k, true, now);
            if immich {
                // to the server: uploaded unless Immich has it, then put into the album
                lib.immich_out.push((id.to_string(), k, true));
            }
        }
        // (a photo that left a collection may now be in none: looked at in this same look, so that a move is not told
        // as a removal)
        if !removes.is_empty() {
            lib.unfiled_at = None;
        }
        for k in removes {
            changed |= lib.replica.set_member(id, &k, false, now);
            if immich {
                lib.immich_out.push((id.to_string(), k, false));
            }
        }
    }
    lib.base.insert(id.to_string(), cur);
    changed
}

fn album_keys(lib: &Lib, a: &Album) -> BTreeSet<String> {
    a.photos.iter().filter_map(|p| lib.ids.get(p).cloned()).collect()
}

fn signature(a: &Album) -> (usize, u64) {
    (a.photos.len(), a.photos.iter().fold(0u64, |h, p| h.wrapping_mul(31).wrapping_add(p.0)))
}

fn scan_albums(cat: &lcc_catalog::Catalog, lib: &mut Lib, mode: Mode, now: u64) -> bool {
    let me = lib.replica.device.clone();
    let mut changed = false;
    if mode == Mode::Catalogue {
        let mut fresh: Vec<&Album> = cat.albums().filter(|a| plain(a) && lib.replica.collection_of_album(a.id.0).is_none()).collect();
        fresh.sort_by_key(|a| (!a.folder, a.id));
        for a in fresh {
            changed |= register(cat, lib, a.id).is_ok();
        }
    }
    let mapped: Vec<(String, u64)> = lib.replica.albums.iter().map(|(id, a)| (id.clone(), *a)).collect();
    for (id, album) in mapped {
        let Some(c) = lib.replica.collection(&id).cloned() else {
            lib.replica.albums.remove(&id);
            continue;
        };
        let Some(a) = cat.album(AlbumId(album)) else {
            // removed here: the owner's removal goes to every device; another device just stops taking it
            if c.owner == me {
                let _ = lib.replica.set_collection_deleted(&id, true, now);
            } else if c.take_of(&me) != Take::None {
                let _ = lib.replica.set_take(&id, Take::None, now);
            }
            lib.replica.albums.remove(&id);
            lib.base.remove(&id);
            lib.album_sig.remove(&album);
            changed = true;
            continue;
        };
        if c.owner == me {
            let parent = if mode == Mode::Catalogue {
                a.parent.and_then(|p| lib.replica.collection_of_album(p.0).map(str::to_string))
            } else {
                c.meta.v.parent.clone()
            };
            changed |= lib.replica.set_collection_meta(&id, &a.name, parent, now).unwrap_or(false);
        }
        if a.folder || c.kind == CollectionKind::Set {
            continue;
        }
        let sig = signature(a);
        if lib.album_sig.get(&album) == Some(&sig) && lib.base.contains_key(&id) {
            continue;
        }
        lib.album_sig.insert(album, sig);
        let cur = album_keys(lib, a);
        changed |= scan_members(cat, lib, &id, cur, now);
    }
    // the photos in no collection, when this device shares them
    let unfiled = format!("unfiled:{me}");
    if lib.replica.collection(&unfiled).is_some_and(|c| !c.gone() && c.grant.v != Grant::None)
        && lib.unfiled_at.is_none_or(|t| t.elapsed() >= UNFILED_EVERY)
    {
        lib.unfiled_at = Some(Instant::now());
        // (one the sharer removed is not this device's to share: `cleanup`)
        let gone = super::cleanup::removed_elsewhere(lib);
        let cur: BTreeSet<String> = cat
            .photos()
            .filter(|p| !p.deleted && !p.local && cat.albums_of(p.id).is_empty())
            .filter_map(|p| {
                let key = lib.ids.get(&p.id)?;
                (!gone.contains_key(key) || !super::cleanup::without_original(lib, p)).then(|| key.clone())
            })
            .collect();
        changed |= scan_members(cat, lib, &unfiled, cur, now);
    }
    changed
}

/// Tells the replica what changed in the catalogue since it last looked. Says whether anything did.
pub(super) fn scan(s: &Session, lib: &mut Lib) -> bool {
    look(&s.catalog, lib)
}

/// The first look at a catalogue just opened: the walks over all its photos, which take seconds in a large one.
/// `cat` may be a copy of the open catalogue: the next [`scan`] finds what changed since by its revision.
pub(super) fn first_look(cat: &lcc_catalog::Catalog, lib: &mut Lib) {
    index_photos(cat, lib);
    if look(cat, lib) {
        super::touched(lib);
    }
}

fn look(cat: &lcc_catalog::Catalog, lib: &mut Lib) -> bool {
    let rev = cat.revision;
    if lib.revision == Some(rev) {
        return false;
    }
    let Some(mode) = in_group(lib) else {
        lib.revision = Some(rev);
        return false;
    };
    let now = now_ms();
    // (albums are compared one by one below, so a change of theirs alone, as each batch of photo details from another
    // device makes, doesn't call for a look at every photo)
    let touched = lib
        .revision
        .and_then(|r| cat.photos_touched_since(r))
        // (a photo that is gone may leave its key to another import of the same bytes, which only a full walk finds)
        .filter(|ids| !ids.iter().any(|id| lib.ids.contains_key(id) && cat.photo(*id).is_none()));
    match &touched {
        Some(ids) => {
            for id in ids {
                reindex(cat, lib, *id);
            }
        }
        None => {
            // (before the keys are read again: which photos are gone)
            let gone: Vec<(PhotoId, String)> = lib.ids.iter().filter(|(id, _)| cat.photo(**id).is_none()).map(|(id, k)| (*id, k.clone())).collect();
            index_photos(cat, lib);
            // (one of them may have been in no collection: that is looked at now, so that its removal is told)
            if !gone.is_empty() {
                lib.unfiled_at = None;
            }
            forget_removed(cat, lib, gone);
        }
    }
    let mut changed = scan_albums(cat, lib, mode, now);
    match touched {
        Some(ids) => {
            for id in ids {
                // (a photo an Immich album lists comes into the replica when it is imported here)
                if let Some(key) = lib.ids.get(&id).cloned()
                    // (one that was in a collection too: imported again, it is entered now, so that edits made
                    // before it is shared again count as edits)
                    && (lib.replica.photos.contains_key(&key) || lib.replica.was_listed(&key))
                {
                    changed |= scan_photo(cat, lib, &key, now);
                }
            }
        }
        None => {
            let members: BTreeSet<&String> = lib.replica.members.values().flat_map(|m| m.keys()).collect();
            let keys: BTreeSet<String> = lib.replica.photos.keys().chain(members).filter(|k| lib.keys.contains_key(*k)).cloned().collect();
            for key in keys {
                changed |= scan_photo(cat, lib, &key, now);
            }
        }
    }
    lib.revision = Some(rev);
    changed
}

/// What another device is told of photo `p`, known here as `key`: its facts and its fields.
pub(super) fn photo_record(s: &Session, lib: &Lib, key: &str, p: &Photo) -> (Value, BTreeMap<String, Value>) {
    let mut info = record::info(p);
    let was = lib.replica.photos.get(key).and_then(|e| e.was.as_deref()).filter(|was| p.content_hash.as_deref() != Some(*was));
    if let (Some(was), Some(facts)) = (was, info.as_object_mut()) {
        facts.insert(WAS.into(), json!(was));
    }
    (info, record::values(p, &s.catalog))
}

/// What to send `peer` now.
pub(super) fn prepare(s: &Session, lib: &Lib, peer: &str) -> (Batch, Outgoing) {
    let r = &lib.replica;
    let left = !r.group.as_ref().is_some_and(|g| g.has(&r.device));
    let mut limit = MAX_ITEMS;
    loop {
        let mut out = r.outgoing(peer, limit);
        if left {
            // a device that left says so and nothing else
            out.refs.retain(|x| *x == Ref::Group);
        }
        let items: Vec<Item> = out
            .refs
            .iter()
            .filter_map(|x| r.item(x, |key| lib.keys.get(key).and_then(|id| s.catalog.photo(*id)).map(|p| photo_record(s, lib, key, p))))
            .collect();
        let size: usize = items.iter().map(|i| serde_json::to_vec(i).map_or(0, |b| b.len())).sum();
        if size > MAX_BATCH_BYTES && limit > 1 {
            limit = (limit / 4).max(1);
            continue;
        }
        // the Immich connections this device shares, once a session to each device of the group
        let accounts = match &lib.share_out {
            Some((_, a)) if !left && r.in_group_with(peer) && !lib.share_sent.contains(peer) => a.clone(),
            _ => Vec::new(),
        };
        // (a photo there is no record of isn't sent: this batch doesn't make its first words heard)
        let sent: std::collections::BTreeSet<&str> =
            items.iter().filter_map(|i| if let Item::Photo { key, .. } = i { Some(key.as_str()) } else { None }).collect();
        out.refs.retain(|x| !matches!(x, Ref::Photo(key) if !sent.contains(key.as_str())));
        drop(sent);
        return (Batch { items, upto: out.upto, more: out.more, ack: None, accounts }, out);
    }
}

/// Merges what `peer` sent. `Err` when it can't be taken now (it is sent again).
pub(super) fn apply(s: &mut Session, lib: &mut Lib, peer: &lcc_peer::Peer, batch: &Batch) -> Result<(), String> {
    let from = peer.device_id.as_str();
    // an edit in progress here is never changed under the hand: the batch waits
    if let Some(i) = &s.interaction
        && let Some(key) = lib.ids.get(&i.photo)
        && batch.items.iter().any(|it| matches!(it, Item::Photo { key: k, .. } if k == key))
    {
        return Err("a photo of the batch is being edited".into());
    }
    if lib.replica.in_group_with(from) {
        let room = lcc_sync::proto::MAX_SHARED.saturating_sub(lib.share_in.len());
        lib.share_in.extend(batch.accounts.iter().filter(|a| a.sane()).take(room).cloned());
    }
    let now = now_ms();
    // what this device held back from `peer` earlier is tried again first (older, so the batch's
    // own items still win where they are later)
    let earlier = lib.replica.take_held(from);
    let mut ahead: Option<u64> = None;
    for whole in earlier.iter().chain(batch.items.iter().take(MAX_ITEMS * 2)) {
        // a write stamped past this device's clock (plus the allowed skew) would beat every later
        // edit here: that part (field by field for a photo) is held back until it is due, so the
        // batch is still confirmed and nothing of it is lost
        let (ready, late) = whole.split_ahead(now);
        if let Some(late) = late {
            ahead = ahead.max(late.ahead_of(now).map(|st| st.t));
            let dropped = lib.replica.hold(from, late);
            if dropped > 0 {
                log::warn!("sync: {dropped} held-back change(s) from {} dropped (too many held)", peer.name);
            }
            lib.dirty = true;
        }
        let Some(item) = ready.as_ref() else { continue };
        if let Item::Group(g) = item {
            let asked = lib.replica.invited.contains(from) || lib.replica.group.as_ref().is_some_and(|mine| mine.devices.contains_key(from));
            if asked {
                lib.replica.merge_group(g, from, now);
            }
            continue;
        }
        if !lib.replica.in_group_with(from) {
            continue;
        }
        match item {
            Item::Group(_) => {}
            Item::Coll(c) => {
                lib.replica.merge_collection(c, from, now);
            }
            Item::Member { coll, key, on } => {
                let key = local_key(lib, key).to_string();
                lib.replica.merge_member(coll, &key, on, from, now);
            }
            Item::Photo { key, info, fields, .. } => {
                let key = &incoming_key(s, lib, key, info);
                // held here but not yet in the replica: what this device has set on it is entered first
                enter(s, lib, key, true, now);
                match lib.keys.get(key).copied() {
                    Some(id) if lib.replica.photos.get(key).is_some_and(|e| e.ghost.is_none()) => {
                        take_fields(s, lib, key, id, fields.iter(), from, &peer.name, now);
                        lib.replica.answer_first_meeting(key, fields, from);
                        keep_was(s, lib, key, info);
                    }
                    _ => {
                        lib.replica.merge_ghost(key, info, fields, from, now);
                    }
                }
            }
        }
    }
    // an empty batch with nothing held back to retry merges nothing: if neither the catalogue nor anything sync shows
    // changed since the last `reconcile`, it would find the catalogue in line
    let idle = earlier.is_empty() && batch.items.is_empty() && lib.reconciled == Some((s.catalog.revision, lib.generation));
    if !idle {
        reconcile(s, lib);
    }
    // (what was left as it was must be what a walk would have found)
    #[cfg(test)]
    if idle {
        assert_eq!(lib.wanting, wanted_now(lib), "the photos still wanted, kept up to date without a walk");
    }
    if let Some(t) = ahead
        && lib.held_told.insert(from.to_string())
    {
        let minutes = t.saturating_sub(now) / 60_000;
        s.notify(crate::notice::Notice::SyncHeldFuture { device: peer.name.clone(), minutes });
    }
    Ok(())
}

fn display_name(lib: &Lib, c: &Collection) -> String {
    match c.kind {
        CollectionKind::Unfiled => {
            let owner = lib.replica.group.as_ref().and_then(|g| g.name_of(&c.owner)).unwrap_or("another device");
            format!("{} ({owner})", c.meta.v.name)
        }
        _ if c.meta.v.name.is_empty() => "Collection".to_string(),
        _ => c.meta.v.name.clone(),
    }
}

/// Where a photo from another device goes: `<catalogue>/Synced/<file name>`, with part of its key in the name when
/// taken. `listed` holds the files the catalogue's photos are at, built on first use and kept by the caller (a batch
/// scans the catalogue once, not per photo); the caller adds the path once its photo is in the catalogue. On Windows the
/// file is called what Windows allows: another system's name can hold a `?` or be `CON.jpg`.
pub(super) fn synced_path(s: &Session, lib: &Lib, listed: &mut Option<HashSet<PathBuf>>, name: &str, key: &str) -> PathBuf {
    let dir = lib.dir.join("Synced");
    let portable = if cfg!(windows) { crate::rename::portable_name(name, '-') } else { String::new() };
    let name = if portable.is_empty() { name } else { portable.as_str() };
    let plain = dir.join(name);
    let listed = listed.get_or_insert_with(|| {
        s.catalog
            .photos()
            .filter_map(|q| match &q.source {
                Source::File { path } => Some(PathBuf::from(path)),
                _ => None,
            })
            .collect()
    });
    if plain.exists() || listed.contains(&plain) {
        let tag: String = key.chars().filter(char::is_ascii_alphanumeric).take(8).collect();
        let (stem, ext) = match name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => (stem, format!(".{ext}")),
            _ => (name, String::new()),
        };
        dir.join(format!("{stem}-{tag}{ext}"))
    } else {
        plain
    }
}

/// A photo another device told of comes into the catalogue (its file follows).
/// `false`: the catalogue couldn't take it, and it is to be tried again.
fn adopt(s: &mut Session, lib: &mut Lib, listed: &mut Option<HashSet<PathBuf>>, key: &str) -> bool {
    let Some(ghost) = lib.replica.photos.get(key).and_then(|e| e.ghost.clone()) else { return true };
    if let Some(id) = lib.keys.get(key).copied() {
        // imported here meanwhile: the same photo, met for the first time
        let (from, told) = lib.replica.photos.get(key).map_or_else(Default::default, |e| {
            let told: BTreeMap<String, Lww<Value>> =
                ghost.values.iter().filter_map(|(n, v)| e.fields.get(n).map(|f| (n.clone(), Lww::new(v.clone(), f.s)))).collect();
            (e.via.clone().unwrap_or_default(), told)
        });
        // (a removal undone after the other device told of the photo: what it said meets the entry as it was)
        let met = bring_back(lib, key, id) || meet(s, lib, id, key);
        if met {
            let name = lib.replica.group.as_ref().and_then(|g| g.name_of(&from)).unwrap_or("another device").to_string();
            take_fields(s, lib, key, id, told.iter(), &from, &name, now_ms());
            keep_was(s, lib, key, &ghost.info);
        }
        return met;
    }
    let name = ghost.info.get("file_name").and_then(Value::as_str).unwrap_or_default().to_string();
    let id = s.catalog.alloc_photo_id();
    let imported = (s.clock)();
    let photo = match record::photo_from(&ghost.info, key, id, "", &imported) {
        Ok(mut p) => {
            p.source = Source::File { path: synced_path(s, lib, listed, &p.file_name, key).to_string_lossy().to_string() };
            p
        }
        Err(e) => {
            log::warn!("sync: `{name}` from another device can't be listed: {e}");
            // (not tried again every time: the record stays as it was told)
            return true;
        }
    };
    let at = match &photo.source {
        Source::File { path } => Some(PathBuf::from(path)),
        _ => None,
    };
    if let Err(e) = s.apply_system(Op::AddPhoto { photo: Box::new(photo) }) {
        log::warn!("sync: `{name}` from another device can't be listed: {e}");
        return false;
    }
    if let (Some(at), Some(listed)) = (at, listed.as_mut()) {
        listed.insert(at);
    }
    lib.keys.insert(key.to_string(), id);
    lib.ids.insert(id, key.to_string());
    // a connected Immich server that has the same original links it (no upload, no second asset)
    crate::cmd::convert::queue_link_check(s, &[id]);
    for (name, v) in &ghost.values {
        if record::FIELDS.contains(&name.as_str())
            && let Err(e) = record::apply(s, id, name, v)
        {
            log::warn!("sync: {e}");
        }
    }
    let digests: Vec<(&str, u64)> =
        s.catalog.photo(id).map(|p| record::digests(p, &s.catalog).into_iter().map(|(n, d, _)| (n, d)).collect()).unwrap_or_default();
    lib.replica.adopt(key, &digests, Depth::None);
    keep_was(s, lib, key, &ghost.info);
    true
}

/// Brings the catalogue in line with the replica: the collections other devices own, the photos
/// they told of that this device takes, and which photos are in each shared collection.
pub(crate) fn reconcile(s: &mut Session, lib: &mut Lib) {
    #[cfg(test)]
    {
        lib.walks.reconcile += 1;
    }
    let Some(mode) = in_group(lib) else { return };
    let me = lib.replica.device.clone();
    // whether something couldn't be brought in line: the next round then tries again
    let mut failed = false;
    // collections of other devices → collections of the catalogue (sets first)
    let mut ids: Vec<(bool, String)> = lib.replica.collections.iter().map(|(id, e)| (e.c.kind != CollectionKind::Set, id.clone())).collect();
    ids.sort();
    for (_, id) in ids {
        let Some(c) = lib.replica.collection(&id).cloned() else { continue };
        if c.owner == me {
            continue;
        }
        let mapped = lib.replica.albums.get(&id).copied().filter(|a| s.catalog.album(AlbumId(*a)).is_some());
        let listed = !c.gone() && c.listed_for(&me, mode) && (mode == Mode::Catalogue || c.grant.v != Grant::None);
        let want = if c.is_immich() {
            // an Immich album is in the catalogue where the account is and the device takes it;
            // its set ("Immich") as long as one of its albums is
            let here = c.immich.as_ref().is_some_and(|r| lib.immich_here.contains(&r.account));
            !c.gone()
                && here
                && match c.kind {
                    CollectionKind::Set => lib
                        .replica
                        .collections
                        .values()
                        .any(|e| e.c.meta.v.parent.as_deref() == Some(id.as_str()) && !e.c.gone() && e.c.take_of(&me) != Take::None),
                    _ => c.take_of(&me) != Take::None,
                }
        } else {
            listed
                && match mode {
                    Mode::Catalogue => true,
                    Mode::Collections => c.kind != CollectionKind::Set && c.take_of(&me) != Take::None,
                }
        };
        match (want, mapped) {
            (true, None) => {
                let aid = s.catalog.alloc_album_id();
                let mut a = Album::new(aid, display_name(lib, &c));
                a.folder = c.kind == CollectionKind::Set;
                if mode == Mode::Catalogue || c.is_immich() {
                    a.parent = c
                        .meta
                        .v
                        .parent
                        .as_ref()
                        .and_then(|p| lib.replica.albums.get(p))
                        .map(|p| AlbumId(*p))
                        .filter(|p| s.catalog.album(*p).is_some_and(|x| x.folder));
                }
                if s.apply_system(Op::AddAlbum { album: a }).is_ok() {
                    lib.replica.albums.insert(id.clone(), aid.0);
                    lib.replica.asked.insert(aid.0);
                    lib.base.insert(id.clone(), BTreeSet::new());
                } else {
                    failed = true;
                }
            }
            (false, Some(a)) => {
                failed |= s.apply_system(Op::RemoveAlbum { id: AlbumId(a) }).is_err();
                lib.replica.albums.remove(&id);
                lib.base.remove(&id);
                lib.album_sig.remove(&a);
            }
            (true, Some(a)) => {
                let name = display_name(lib, &c);
                if s.catalog.album(AlbumId(a)).is_some_and(|x| x.name != name) {
                    failed |= s.apply_system(Op::RenameAlbum { id: AlbumId(a), name }).is_err();
                }
            }
            (false, None) => {}
        }
    }
    // photos told of that this device takes (or imported meanwhile). An Immich album's photos
    // come in from the server, as this device took them (link-only or the original); one told of
    // by another device first waits for that import rather than coming in as the other device's.
    let ghosts: Vec<String> =
        lib.replica.ghosts().filter(|k| lib.keys.contains_key(*k) || lib.replica.depth_from_peers(k) >= Depth::Thumb).cloned().collect();
    let mut listed = None;
    for key in ghosts {
        failed |= !adopt(s, lib, &mut listed, &key);
    }
    // a collection's photo that is held here comes into the replica: the other devices are told what is set on it
    // here, and it isn't asked for
    let held: Vec<String> = lib
        .replica
        .members
        .values()
        .flat_map(|m| m.iter().filter(|(k, e)| e.on.v && lib.keys.contains_key(*k) && !lib.replica.photos.contains_key(*k)).map(|(k, _)| k.clone()))
        .collect();
    let now = now_ms();
    for key in held {
        failed |= !enter(s, lib, &key, false, now);
    }
    // which photos are in each shared collection
    let mapped: Vec<(String, u64)> = lib.replica.albums.iter().map(|(id, a)| (id.clone(), *a)).collect();
    for (id, album) in mapped {
        let Some(a) = s.catalog.album(AlbumId(album)) else { continue };
        if a.folder {
            continue;
        }
        let cur = album_keys(lib, a);
        let mut photos = a.photos.clone();
        let before = photos.len();
        let off = |k: &String| lib.replica.members.get(&id).and_then(|m| m.get(k)).is_some_and(|e| !e.on.v);
        photos.retain(|p| lib.ids.get(p).is_none_or(|k| !off(k)));
        let mut changed = photos.len() != before;
        for k in lib.replica.members_of(&id) {
            if !cur.contains(k)
                && let Some(p) = lib.keys.get(k)
            {
                photos.push(*p);
                changed = true;
            }
        }
        if changed && s.apply_system(Op::SetAlbumPhotos { id: AlbumId(album), photos }).is_err() {
            failed = true;
            continue;
        }
        // (a collection `scan` hasn't looked at yet keeps its first look: what is in it now is new to the replica)
        if lib.base.contains_key(&id)
            && let Some(a) = s.catalog.album(AlbumId(album))
        {
            // an album left as it was has the keys it had a moment ago
            let now = if changed { album_keys(lib, a) } else { cur };
            lib.album_sig.insert(album, signature(a));
            lib.base.insert(id, now);
        }
    }
    lib.wanting = wanted_now(lib);
    lib.reconciled = (!failed).then_some((s.catalog.revision, lib.generation));
}

/// The files to ask `peer` for.
pub(super) fn wants(s: &Session, lib: &mut Lib, peer: &str) -> Vec<Want> {
    lib.missing.retain(|_, at| at.elapsed() < ASK_AGAIN);
    let smart_dir = s.media.smart_dir.clone();
    let thumb_dir = s.media.thumb_dir.clone();
    let mut out = Vec::new();
    // photos opened in the editor first (latest first), then the rest in order
    let opened = lib.opened.iter().filter(|k| lib.wanting.contains(*k));
    // what is left of the turn, in thumbnails
    let mut room = WANTS;
    for key in opened.chain(lib.wanting.iter().filter(|k| !lib.opened.contains(*k))) {
        if room == 0 {
            break;
        }
        if lib.missing.contains_key(&(peer.to_string(), key.clone())) {
            continue;
        }
        let Some(p) = lib.keys.get(key).and_then(|id| s.catalog.photo(*id)) else { continue };
        let Source::File { path } = &p.source else { continue };
        let had = out.len();
        match lib.depth_from_peers(key) {
            // (a link-only photo's original comes from Immich, and its file here is the preview)
            Depth::Full if !path.is_empty() && !crate::remote::is_link_only(p) => {
                out.push(Want { key: key.clone(), depth: Depth::Full, dest: PathBuf::from(path) })
            }
            Depth::Preview => {
                if let Some(dir) = &smart_dir {
                    out.push(Want { key: key.clone(), depth: Depth::Preview, dest: crate::smart::sharded_file_path(dir, p) });
                }
            }
            Depth::Thumb => {
                if let Some(dir) = &thumb_dir {
                    out.push(Want { key: key.clone(), depth: Depth::Thumb, dest: crate::smart::sharded_file_path(dir, p) });
                }
            }
            _ => {}
        }
        if let Some(w) = out.get(had..).and_then(<[Want]>::first) {
            room = room.saturating_sub(if w.depth == Depth::Thumb { 1 } else { WANTS.div_ceil(BIG_WANTS) });
        }
    }
    out
}

/// The original of photo `id` came. When its bytes are not those the photo's record told of (metadata was written into
/// the original on the device it came from, before or after the record was sent), the catalogue describes the file that
/// is here now: its size, dimensions and content hash, for the photo and its virtual copies. The SHA-1, which names the
/// photo on every device, stays. A photo without a content hash is left as one whose original is still to be read.
pub(super) fn original_arrived(s: &mut Session, id: PhotoId, file: &Arrived) {
    let Some(ph) = s.catalog.photo(id).cloned() else { return };
    let mut ops = Vec::new();
    for p in std::iter::once(id).chain(s.catalog.copies_of(id)).filter_map(|id| s.catalog.photo(id)) {
        let Some(old) = p.content_hash.as_deref() else { continue };
        let base = crate::sync::base_hash(old);
        if base == file.content || !crate::cmd::convert::shares_reload_source(p, &ph) {
            continue;
        }
        // (the `:dup` mark of a duplicate imported on purpose is kept)
        let mark = old.get(base.len()..).unwrap_or_default();
        // (the recorded size turned is no other size: which way is up is settled when the file is decoded)
        let (width, height) = file.pixels.filter(|&(w, h)| (h, w) != (p.width, p.height)).unwrap_or((p.width, p.height));
        ops.push(Op::SetContent {
            id: p.id,
            width,
            height,
            file_size: file.size,
            content_hash: Some(format!("{}{mark}", file.content)),
            preview_only: p.preview_only.clone(),
            preview_checked: p.preview_checked.clone(),
        });
    }
    if ops.is_empty() {
        return;
    }
    if let Err(e) = s.apply_system(Op::Batch { ops }) {
        log::warn!("sync: photo {}: its original came, but the catalogue's record of the file could not be changed: {e}", id.0);
    }
}

/// Where the files `peer` asks for are. `Err(true)`: being made, ask again; `Err(false)`: not
/// here, or `peer` may not have it. A thumbnail or smart preview that isn't built yet, of a photo
/// whose original is here, goes to the front of the builder's queue ([`super::build::urgent`]); the
/// builder makes the rest ahead of their asking.
pub(super) fn locate(s: &mut Session, lib: &mut Lib, peer: &str, wants: &[(String, Depth)]) -> Vec<Result<Here, bool>> {
    let smart_dir = s.media.smart_dir.clone();
    let thumb_dir = s.media.thumb_dir.clone();
    // (photo, depth, where its answer goes) of the proxies to make now
    let mut build: Vec<(lcc_catalog::PhotoId, Depth, usize)> = Vec::new();
    let mut found: Vec<Result<Here, bool>> = Vec::with_capacity(wants.len());
    for (i, (key, depth)) in wants.iter().enumerate() {
        let r = (|| {
            let key = local_key(lib, key);
            if !lib.replica.may_fetch(peer, key, *depth) {
                return Err(false);
            }
            let have = lib.replica.photos.get(key).map_or(Depth::None, |e| e.have);
            let p = lib.keys.get(key).and_then(|id| s.catalog.photo(*id)).ok_or(false)?;
            let Source::File { path } = &p.source else { return Err(false) };
            let dir = match depth {
                Depth::Full if have >= Depth::Full => {
                    let content = p.content_hash.as_deref().map(|h| crate::sync::base_hash(h).to_string());
                    return Ok(Here { path: PathBuf::from(path), content });
                }
                Depth::Preview => smart_dir.as_ref(),
                Depth::Thumb => thumb_dir.as_ref(),
                _ => return Err(false),
            };
            let proxy = crate::smart::sharded_file_path(dir.ok_or(false)?, p);
            if proxy.is_file() {
                Ok(Here { path: proxy, content: None })
            } else if have >= Depth::Full {
                // made from the original now; the other device asks again
                build.push((p.id, *depth, i));
                Err(true)
            } else {
                Err(false)
            }
        })();
        found.push(r);
    }
    for (id, depth, i) in build {
        #[cfg(not(target_arch = "wasm32"))]
        let made = super::build::urgent(s, lib, id, depth).is_ok();
        #[cfg(target_arch = "wasm32")]
        let made = {
            let _ = (id, depth);
            false
        };
        if !made && let Some(r) = found.get_mut(i) {
            *r = Err(false);
        }
    }
    found
}
