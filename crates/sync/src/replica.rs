use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::clock::{Clock, Lww, Stamp};
use crate::model::{Collection, CollectionKind, DeviceInfo, Grant, Group, Mode, Take, clean};
use crate::pill::Depth;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Ref {
    Group,
    Coll(String),
    Member(String, String),
    Photo(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Item {
    Group(Group),
    Coll(Collection),
    Member {
        coll: String,
        key: String,
        on: Lww<bool>,
    },
    Photo {
        key: String,
        info: Value,
        fields: BTreeMap<String, Lww<Value>>,
        #[serde(default)]
        here: Depth,
    },
}

impl Item {
    pub fn ahead_of(&self, now_ms: u64) -> Option<Stamp> {
        let stamps: Vec<Stamp> = match self {
            Item::Group(g) => g.devices.values().map(|d| d.s).collect(),
            Item::Coll(c) => coll_stamps(c),
            Item::Member { on, .. } => vec![on.s],
            Item::Photo { fields, .. } => fields.values().map(|f| f.s).collect(),
        };
        stamps.into_iter().filter(|s| s.ahead_of(now_ms)).max()
    }

    pub fn split_ahead(&self, now_ms: u64) -> (Option<Item>, Option<Item>) {
        if self.ahead_of(now_ms).is_none() {
            return (Some(self.clone()), None);
        }
        match self {
            Item::Photo { key, info, fields, here } => {
                let (late, ok): (BTreeMap<_, _>, BTreeMap<_, _>) =
                    fields.iter().map(|(k, v)| (k.clone(), v.clone())).partition(|(_, v)| v.s.ahead_of(now_ms));
                let part = |fields: BTreeMap<String, Lww<Value>>, info: Value| Item::Photo { key: key.clone(), info, fields, here: *here };
                let ready = (!ok.is_empty() || !info.is_null()).then(|| part(ok, info.clone()));
                (ready, Some(part(late, Value::Null)))
            }
            Item::Group(g) => {
                let (late, ok): (BTreeMap<_, _>, BTreeMap<_, _>) =
                    g.devices.iter().map(|(k, v)| (k.clone(), v.clone())).partition(|(_, v)| v.s.ahead_of(now_ms));
                let part = |devices| Item::Group(Group { devices, ..g.clone() });
                ((!ok.is_empty()).then(|| part(ok)), Some(part(late)))
            }
            Item::Coll(_) | Item::Member { .. } => (None, Some(self.clone())),
        }
    }
}

fn coll_stamps(c: &Collection) -> Vec<Stamp> {
    let mut v = vec![c.meta.s, c.grant.s, c.deleted.s];
    v.extend(c.takes.values().map(|t| t.s));
    v
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldState {
    pub d: u64,
    pub s: Stamp,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Ghost {
    pub info: Value,
    pub values: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PhotoEntry {
    pub fields: BTreeMap<String, FieldState>,
    pub seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(default)]
    pub have: Depth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ghost: Option<Box<Ghost>>,
    /// The key the photo had before [`Replica::rekey`]: another device may still list it under that one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberEntry {
    pub on: Lww<bool>,
    pub seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollEntry {
    pub c: Collection,
    pub seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub acked: u64,
    #[serde(default)]
    pub resend: BTreeSet<Ref>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outgoing {
    pub refs: Vec<Ref>,
    pub upto: u64,
    pub resent: Vec<Ref>,
    pub more: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    NoGroup,
    AlreadyInGroup,
    NameTaken(String),
    NoCollection,
    NotOwner,
    Owner,
    NotAllowed,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::NoGroup => f.write_str("this catalogue isn't syncing with another device"),
            Refused::AlreadyInGroup => f.write_str("this catalogue already syncs; stop that sync first"),
            Refused::NameTaken(n) => write!(f, "another device is already called `{n}`; give this one another name"),
            Refused::NoCollection => f.write_str("no such shared collection"),
            Refused::NotOwner => f.write_str("only the device that made the collection can change that"),
            Refused::Owner => f.write_str("this device made the collection; set what it allows instead"),
            Refused::NotAllowed => f.write_str("the collection's owner doesn't allow that"),
        }
    }
}

const MAX_ID: usize = 128;
const MAX_FIELDS: usize = 32;
pub const MAX_HELD: usize = 1024;

fn ok_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_ID && !s.chars().any(char::is_control)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Replica {
    pub device: String,
    pub group: Option<Group>,
    #[serde(default)]
    group_seq: u64,
    #[serde(default)]
    group_via: Option<String>,
    #[serde(default)]
    pub invited: BTreeSet<String>,
    #[serde(default)]
    pub collections: BTreeMap<String, CollEntry>,
    #[serde(default)]
    pub albums: BTreeMap<String, u64>,
    #[serde(default)]
    pub asked: BTreeSet<u64>,
    #[serde(default)]
    pub members: BTreeMap<String, BTreeMap<String, MemberEntry>>,
    #[serde(default)]
    pub photos: HashMap<String, PhotoEntry>,
    #[serde(default)]
    pub cursors: BTreeMap<String, Cursor>,
    #[serde(default)]
    pub private_immich: BTreeSet<String>,
    /// The level this device chose for everything from another one, by that device's id: its collections that are
    /// told of or first allowed later are kept at it. This device's alone, never sent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub everything: BTreeMap<String, Take>,
    /// The collections of other devices whose level the person picked here: they stay at it. Every other one is kept
    /// as everything from its device is, once a level for that is stored. This device's alone, never sent.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub by_hand: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_roll: Option<String>,
    #[serde(default)]
    pub clock: Clock,
    #[serde(default)]
    pub seq: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub held: BTreeMap<String, Vec<Item>>,
    #[serde(skip)]
    by_seq: BTreeMap<u64, Ref>,
}

impl Replica {
    pub fn new(device: &str) -> Replica {
        Replica { device: device.to_string(), ..Default::default() }
    }

    pub fn rebuild(&mut self) {
        self.by_seq.clear();
        if self.group.is_some() && self.group_seq > 0 {
            self.by_seq.insert(self.group_seq, Ref::Group);
        }
        for (id, e) in &self.collections {
            self.by_seq.insert(e.seq, Ref::Coll(id.clone()));
        }
        for (coll, keys) in &self.members {
            for (key, e) in keys {
                self.by_seq.insert(e.seq, Ref::Member(coll.clone(), key.clone()));
            }
        }
        for (key, e) in &self.photos {
            self.by_seq.insert(e.seq, Ref::Photo(key.clone()));
        }
        self.seq = self.seq.max(self.by_seq.keys().next_back().copied().unwrap_or(0));
    }

    fn next_seq(&mut self, old: u64, r: Ref) -> u64 {
        self.by_seq.remove(&old);
        self.seq = self.seq.saturating_add(1);
        self.by_seq.insert(self.seq, r);
        self.seq
    }

    fn via_for(&self, old_seq: u64, old_via: Option<&str>, from: Option<&str>) -> Option<String> {
        let from = from?;
        let owed = old_seq > self.cursors.get(from).map_or(0, |c| c.acked) && old_via != Some(from);
        (!owed).then(|| from.to_string())
    }

    pub fn mode(&self) -> Option<Mode> {
        self.group.as_ref().map(|g| g.mode)
    }

    pub fn peers(&self) -> Vec<String> {
        self.group.iter().flat_map(|g| g.members()).map(|(id, _)| id.clone()).filter(|id| *id != self.device).collect()
    }

    pub fn in_group_with(&self, device: &str) -> bool {
        self.group.as_ref().is_some_and(|g| g.has(&self.device) && g.has(device))
    }

    fn stamp(&mut self, now_ms: u64) -> Stamp {
        let device = self.device.clone();
        self.clock.tick(now_ms, &device)
    }

    pub fn start_group(&mut self, id: &str, mode: Mode, keeper: Option<String>, my_name: &str, now_ms: u64) -> Result<(), Refused> {
        if self.group.as_ref().is_some_and(|g| g.has(&self.device)) {
            return Err(Refused::AlreadyInGroup);
        }
        let s = self.stamp(now_ms);
        let mut devices = BTreeMap::new();
        devices.insert(self.device.clone(), Lww::new(DeviceInfo { name: clean(my_name), left: false }, s));
        // (invitations still out were for a group this device is no longer in)
        self.invited.clear();
        self.group = Some(Group { id: id.to_string(), mode, keeper, devices });
        self.group_via = None;
        self.group_seq = self.next_seq(self.group_seq, Ref::Group);
        Ok(())
    }

    pub fn join_group(&mut self, group: &Group, my_name: &str, now_ms: u64) -> Result<(), Refused> {
        if self.group.as_ref().is_some_and(|g| g.has(&self.device) && g.id != group.id) {
            return Err(Refused::AlreadyInGroup);
        }
        if group.name_taken(my_name, &self.device) {
            return Err(Refused::NameTaken(clean(my_name)));
        }
        let s = self.stamp(now_ms);
        let mut g = Group { id: group.id.clone(), mode: group.mode, keeper: group.keeper.clone(), devices: BTreeMap::new() };
        g.merge(group);
        g.devices.insert(self.device.clone(), Lww::new(DeviceInfo { name: clean(my_name), left: false }, s));
        if !self.group.as_ref().is_some_and(|g| g.has(&self.device)) {
            // (invitations still out were for a group this device is no longer in)
            self.invited.clear();
        }
        self.group = Some(g);
        self.forget_levels(None);
        self.group_via = None;
        self.group_seq = self.next_seq(self.group_seq, Ref::Group);
        Ok(())
    }

    pub fn rename_me(&mut self, name: &str, now_ms: u64) -> Result<(), Refused> {
        let me = self.device.clone();
        let Some(g) = &self.group else { return Ok(()) };
        if !g.has(&me) {
            return Ok(());
        }
        if g.name_taken(name, &me) {
            return Err(Refused::NameTaken(clean(name)));
        }
        let s = self.stamp(now_ms);
        if let Some(g) = &mut self.group {
            g.devices.insert(me, Lww::new(DeviceInfo { name: clean(name), left: false }, s));
        }
        self.group_via = None;
        self.group_seq = self.next_seq(self.group_seq, Ref::Group);
        Ok(())
    }

    pub fn leave(&mut self, device: &str, now_ms: u64) -> Result<(), Refused> {
        let s = self.stamp(now_ms);
        let g = self.group.as_mut().ok_or(Refused::NoGroup)?;
        let name = g.name_of(device).unwrap_or_default().to_string();
        g.devices.insert(device.to_string(), Lww::new(DeviceInfo { name, left: true }, s));
        self.group_via = None;
        self.group_seq = self.next_seq(self.group_seq, Ref::Group);
        if device == self.device {
            self.invited.clear();
        } else {
            self.invited.remove(device);
        }
        let other = (device != self.device).then_some(device);
        self.forget_levels(other);
        Ok(())
    }

    pub fn hold(&mut self, from: &str, item: Item) -> usize {
        if !ok_id(from) {
            return 1;
        }
        self.held.entry(from.to_string()).or_default().push(item);
        let mut dropped = 0;
        while self.held.values().map(Vec::len).sum::<usize>() > MAX_HELD {
            let Some(list) = self.held.values_mut().max_by_key(|l| l.len()) else { break };
            if list.is_empty() {
                break;
            }
            list.remove(0);
            dropped += 1;
        }
        self.held.retain(|_, l| !l.is_empty());
        dropped
    }

    pub fn take_held(&mut self, from: &str) -> Vec<Item> {
        self.held.remove(from).unwrap_or_default()
    }

    pub fn merge_group(&mut self, g: &Group, from: &str, now_ms: u64) -> bool {
        let g =
            &Group { devices: g.devices.iter().filter(|(_, d)| !d.s.ahead_of(now_ms)).map(|(k, d)| (k.clone(), d.clone())).collect(), ..g.clone() };
        let Some(mine) = &mut self.group else { return false };
        for d in g.devices.values() {
            self.clock.observe_at(d.s, now_ms);
        }
        let before: Vec<String> = mine.members().map(|(id, _)| id.clone()).collect();
        if !mine.merge(g) {
            return false;
        }
        // (what was chosen for a device that is gone; all of it, when this one is what was removed)
        let gone: Vec<Option<String>> = if mine.has(&self.device) {
            self.everything
                .keys()
                .cloned()
                .chain(self.collections.values().map(|e| e.c.owner.clone()))
                .filter(|d| *d != self.device && !mine.has(d))
                .map(Some)
                .collect()
        } else {
            vec![None]
        };
        let joined: Vec<String> = mine.members().map(|(id, _)| id.clone()).filter(|id| !before.contains(id)).collect();
        self.group_via = self.via_for(self.group_seq, self.group_via.as_deref(), Some(from));
        self.group_seq = self.next_seq(self.group_seq, Ref::Group);
        for d in joined {
            self.invited.remove(&d);
            let ids: Vec<String> = self.collections.keys().cloned().collect();
            let c = self.cursors.entry(d).or_default();
            c.resend.extend(ids.into_iter().map(Ref::Coll));
        }
        for d in gone {
            self.forget_levels(d.as_deref());
        }
        true
    }

    /// Drops what was chosen here to keep of `device`'s collections, or (`None`) of every device's.
    fn forget_levels(&mut self, device: Option<&str>) {
        let Some(device) = device else {
            self.everything.clear();
            self.by_hand.clear();
            return;
        };
        self.everything.remove(device);
        let collections = &self.collections;
        self.by_hand.retain(|id| collections.get(id).is_none_or(|e| e.c.owner != device));
    }

    pub fn collection(&self, id: &str) -> Option<&Collection> {
        self.collections.get(id).map(|e| &e.c)
    }

    pub fn collection_of_album(&self, album: u64) -> Option<&str> {
        self.albums.iter().find(|(_, a)| **a == album).map(|(id, _)| id.as_str())
    }

    fn reshare(&mut self, id: &str, before: Option<&Collection>) {
        let Some(now) = self.collections.get(id).map(|e| e.c.clone()) else { return };
        let devices: Vec<String> = self.peers();
        for d in devices {
            if now.shares_with(&d) && !before.is_some_and(|b| b.shares_with(&d)) {
                let keys: Vec<String> = self.members.get(id).map(|m| m.keys().cloned().collect()).unwrap_or_default();
                let c = self.cursors.entry(d).or_default();
                for k in keys {
                    c.resend.insert(Ref::Member(id.to_string(), k.clone()));
                    c.resend.insert(Ref::Photo(k));
                }
            }
        }
    }

    fn touch_collection(&mut self, id: &str, via: Option<&str>, before: Option<&Collection>) {
        let (old, old_via) = self.collections.get(id).map_or((0, None), |e| (e.seq, e.via.clone()));
        let via = self.via_for(old, old_via.as_deref(), via);
        let seq = self.next_seq(old, Ref::Coll(id.to_string()));
        if let Some(e) = self.collections.get_mut(id) {
            e.seq = seq;
            e.via = via;
        }
        self.reshare(id, before);
    }

    pub fn add_collection(
        &mut self,
        id: &str,
        kind: CollectionKind,
        name: &str,
        parent: Option<String>,
        grant: Grant,
        album: Option<u64>,
        now_ms: u64,
    ) {
        let s = self.stamp(now_ms);
        let c = Collection::new(id, &self.device, kind, name, parent, grant, s);
        self.collections.insert(id.to_string(), CollEntry { c, seq: 0, via: None });
        if let Some(a) = album {
            self.albums.insert(id.to_string(), a);
        }
        self.touch_collection(id, None, None);
    }

    fn edit_collection(
        &mut self,
        id: &str,
        now_ms: u64,
        f: impl FnOnce(&mut Collection, Stamp, &str) -> Result<bool, Refused>,
    ) -> Result<bool, Refused> {
        let before = self.collection(id).cloned().ok_or(Refused::NoCollection)?;
        let s = self.stamp(now_ms);
        let me = self.device.clone();
        let e = self.collections.get_mut(id).ok_or(Refused::NoCollection)?;
        let changed = f(&mut e.c, s, &me)?;
        if changed {
            self.touch_collection(id, None, Some(&before));
        }
        Ok(changed)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn immich_collection(&mut self, id: &str, account: &str, album: Option<&str>, name: &str, parent: Option<String>, now_ms: u64) -> bool {
        if !ok_id(id) || !ok_id(account) {
            return false;
        }
        let meta = crate::model::CollectionMeta { name: clean(name), parent };
        match self.collections.get(id) {
            Some(e) if e.c.meta.v == meta => false,
            Some(_) => {
                let before = self.collection(id).cloned();
                let s = self.stamp(now_ms);
                if let Some(e) = self.collections.get_mut(id) {
                    e.c.meta = Lww::new(meta, s);
                }
                self.touch_collection(id, None, before.as_ref());
                true
            }
            None => {
                let s = self.stamp(now_ms);
                let kind = if album.is_some() { CollectionKind::Album } else { CollectionKind::Set };
                let owner = format!("{}{account}", crate::model::IMMICH_OWNER);
                let mut c = Collection::new(id, &owner, kind, &meta.name, meta.parent, Grant::Sync, s);
                c.immich = Some(crate::model::ImmichRef { account: account.to_string(), album: album.unwrap_or_default().to_string() });
                self.collections.insert(id.to_string(), CollEntry { c, seq: 0, via: None });
                self.touch_collection(id, None, None);
                true
            }
        }
    }

    pub fn set_immich_gone(&mut self, id: &str, gone: bool, now_ms: u64) -> Result<bool, Refused> {
        self.edit_collection(id, now_ms, |c, s, _| {
            if !c.is_immich() {
                return Err(Refused::NotOwner);
            }
            let changed = c.deleted.v != gone;
            if changed {
                c.deleted = Lww::new(gone, s);
            }
            Ok(changed)
        })
    }

    pub fn is_private(&self, c: &Collection) -> bool {
        c.is_immich() && c.immich.as_ref().is_some_and(|r| self.private_immich.contains(&r.account))
    }

    pub fn set_grant(&mut self, id: &str, grant: Grant, now_ms: u64) -> Result<bool, Refused> {
        self.edit_collection(id, now_ms, |c, s, me| {
            if c.owner != me {
                return Err(Refused::NotOwner);
            }
            let changed = c.grant.v != grant;
            if changed {
                c.grant = Lww::new(grant, s);
            }
            Ok(changed)
        })
    }

    /// The person's own choice for one collection: it stays at `take`, whatever is chosen for everything.
    pub fn set_take(&mut self, id: &str, take: Take, now_ms: u64) -> Result<bool, Refused> {
        let changed = self.put_take(id, take, now_ms)?;
        self.by_hand.insert(id.to_string());
        Ok(changed)
    }

    /// The person's "same as everything" for one collection: it follows its device's level again.
    pub fn take_same(&mut self, id: &str, now_ms: u64) -> Result<(), Refused> {
        let c = self.collection(id).ok_or(Refused::NoCollection)?;
        // (an Immich album is no device's: there is no level for it to follow)
        if c.is_immich() {
            return Err(Refused::NotAllowed);
        }
        let take = self.everything_from(&c.owner).within(c.grant.v);
        self.put_take(id, take, now_ms)?;
        self.by_hand.remove(id);
        Ok(())
    }

    fn put_take(&mut self, id: &str, take: Take, now_ms: u64) -> Result<bool, Refused> {
        self.edit_collection(id, now_ms, |c, s, me| {
            if c.owner == me {
                return Err(Refused::Owner);
            }
            // (an Immich album's files come from the server, which has previews and originals only)
            if take > c.grant.v.most() || (c.is_immich() && (take > Take::FullQuality || take == Take::Thumbnails)) {
                return Err(Refused::NotAllowed);
            }
            let changed = c.takes.get(me).is_none_or(|t| t.v != take);
            if changed {
                c.takes.insert(me.to_string(), Lww::new(take, s));
            }
            Ok(changed)
        })
    }

    /// The collections of `owner` that "everything from it" speaks of: not a set, not gone, not an Immich album
    /// (those are no device's), and allowed.
    fn everything_of<'a>(&'a self, owner: &'a str) -> impl Iterator<Item = &'a Collection> + 'a {
        self.collections
            .values()
            .map(|e| &e.c)
            .filter(move |c| c.owner == owner && !c.is_immich() && !c.gone() && c.kind != CollectionKind::Set && c.grant.v != Grant::None)
    }

    /// How much everything of `owner` is kept at here: what was chosen, or before anything was, what most of its
    /// collections have (one capped at what its owner allows counting as having more; the lower of two as common).
    pub fn everything_from(&self, owner: &str) -> Take {
        if let Some(take) = self.everything.get(owner) {
            return *take;
        }
        let me = self.device.as_str();
        let mut levels: Vec<Take> = self.everything_of(owner).map(|c| c.take_of(me)).collect();
        levels.sort();
        levels.dedup();
        let mut best = (0, Take::None);
        for level in levels {
            let n = self.everything_of(owner).filter(|c| c.take_of(me) == level.within(c.grant.v)).count();
            if n > best.0 {
                best = (n, level);
            }
        }
        best.1
    }

    /// Keeps everything of `owner` at `take`: its collections not set by hand, each as far as their owner allows.
    /// The first time, one kept otherwise than everything was until then counts as set by hand, so it stays.
    pub fn take_everything(&mut self, owner: &str, take: Take, now_ms: u64) -> Result<(), Refused> {
        if owner == self.device {
            return Err(Refused::Owner);
        }
        if !self.in_group_with(owner) {
            return Err(Refused::NoGroup);
        }
        if !self.everything.contains_key(owner) {
            let was = self.everything_from(owner);
            let differ: Vec<String> = self
                .everything_of(owner)
                .filter(|c| c.takes.contains_key(&self.device) && c.take_of(&self.device) != was.within(c.grant.v))
                .map(|c| c.id.clone())
                .collect();
            self.by_hand.extend(differ);
        }
        self.everything.insert(owner.to_string(), take);
        let ids: Vec<String> = self.everything_of(owner).map(|c| c.id.clone()).collect();
        for id in ids {
            self.follow_everything(&id, now_ms);
        }
        Ok(())
    }

    /// Keeps a collection of another device as everything from it is, unless it was set by hand or no level is stored.
    fn follow_everything(&mut self, id: &str, now_ms: u64) {
        let Some(c) = self.collection(id) else { return };
        let Some(&level) = self.everything.get(&c.owner) else { return };
        if self.by_hand.contains(id)
            || c.is_immich()
            || c.gone()
            || c.kind == CollectionKind::Set
            || c.grant.v == Grant::None
            || c.owner == self.device
        {
            return;
        }
        // (nothing is written to say that nothing is kept of a new one)
        if level == Take::None && !c.takes.contains_key(&self.device) {
            return;
        }
        let take = level.within(c.grant.v);
        // (it is within what the owner allows, so nothing refuses it)
        let _ = self.put_take(id, take, now_ms);
    }

    pub fn set_collection_meta(&mut self, id: &str, name: &str, parent: Option<String>, now_ms: u64) -> Result<bool, Refused> {
        self.edit_collection(id, now_ms, |c, s, me| {
            if c.owner != me {
                return Err(Refused::NotOwner);
            }
            let meta = crate::model::CollectionMeta { name: clean(name), parent };
            let changed = c.meta.v != meta;
            if changed {
                c.meta = Lww::new(meta, s);
            }
            Ok(changed)
        })
    }

    pub fn set_collection_deleted(&mut self, id: &str, deleted: bool, now_ms: u64) -> Result<bool, Refused> {
        self.edit_collection(id, now_ms, |c, s, me| {
            if c.owner != me {
                return Err(Refused::NotOwner);
            }
            let changed = c.deleted.v != deleted;
            if changed {
                c.deleted = Lww::new(deleted, s);
            }
            Ok(changed)
        })
    }

    pub fn merge_collection(&mut self, c: &Collection, from: &str, now_ms: u64) -> bool {
        if !ok_id(&c.id) || !ok_id(&c.owner) || coll_stamps(c).iter().any(|s| s.ahead_of(now_ms)) {
            return false;
        }
        for s in coll_stamps(c) {
            self.clock.observe_at(s, now_ms);
        }
        let before = self.collection(&c.id).cloned();
        let changed = match self.collections.get_mut(&c.id) {
            Some(e) => e.c.merge(c),
            None => {
                let mut fresh = Collection::new(&c.id, &c.owner, c.kind, "", None, Grant::None, Stamp::ZERO);
                fresh.merge(c);
                self.collections.insert(c.id.clone(), CollEntry { c: fresh, seq: 0, via: None });
                true
            }
        };
        if changed {
            self.touch_collection(&c.id, Some(from), before.as_ref());
            if self.collection(&c.id).is_some_and(|c| c.gone()) {
                self.by_hand.remove(&c.id);
            }
            self.follow_everything(&c.id, now_ms);
        }
        changed
    }

    pub fn collections_of<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a Collection> + 'a {
        self.collections.iter().filter(move |(id, _)| self.members.get(*id).and_then(|m| m.get(key)).is_some_and(|e| e.on.v)).map(|(_, e)| &e.c)
    }

    pub fn members_of<'a>(&'a self, coll: &str) -> impl Iterator<Item = &'a String> + 'a {
        self.members.get(coll).into_iter().flat_map(|m| m.iter()).filter(|(_, e)| e.on.v).map(|(k, _)| k)
    }

    fn touch_member(&mut self, coll: &str, key: &str, via: Option<&str>) {
        let old = self.members.get(coll).and_then(|m| m.get(key)).map_or(0, |e| e.seq);
        let seq = self.next_seq(old, Ref::Member(coll.to_string(), key.to_string()));
        let mut on = false;
        if let Some(e) = self.members.get_mut(coll).and_then(|m| m.get_mut(key)) {
            e.seq = seq;
            e.via = via.map(str::to_string);
            on = e.on.v;
        }
        if on {
            let Some(c) = self.collection(coll).cloned() else { return };
            for d in self.peers() {
                if c.shares_with(&d) && via != Some(d.as_str()) {
                    self.cursors.entry(d).or_default().resend.insert(Ref::Photo(key.to_string()));
                }
            }
        }
    }

    pub fn set_member(&mut self, coll: &str, key: &str, on: bool, now_ms: u64) -> bool {
        if self.members.get(coll).and_then(|m| m.get(key)).map_or(!on, |e| e.on.v == on) {
            return false;
        }
        let s = self.stamp(now_ms);
        self.members.entry(coll.to_string()).or_default().entry(key.to_string()).or_default().on = Lww::new(on, s);
        self.touch_member(coll, key, None);
        true
    }

    pub fn merge_member(&mut self, coll: &str, key: &str, on: &Lww<bool>, from: &str, now_ms: u64) -> bool {
        if !ok_id(coll) || !ok_id(key) || !self.clock.observe_at(on.s, now_ms) {
            return false;
        }
        let e = self.members.entry(coll.to_string()).or_default().entry(key.to_string()).or_insert_with(|| MemberEntry {
            on: Lww::new(false, Stamp::ZERO),
            seq: 0,
            via: None,
        });
        let fresh = e.seq == 0;
        if !e.on.merge(on) && !fresh {
            return false;
        }
        self.touch_member(coll, key, Some(from));
        true
    }

    fn touch_photo(&mut self, key: &str, via: Option<&str>) {
        let (old, old_via) = self.photos.get(key).map_or((0, None), |e| (e.seq, e.via.clone()));
        let via = if old == 0 { via.map(str::to_string) } else { self.via_for(old, old_via.as_deref(), via) };
        let seq = self.next_seq(old, Ref::Photo(key.to_string()));
        if let Some(e) = self.photos.get_mut(key) {
            e.seq = seq;
            e.via = via;
        }
    }

    pub fn local_photo(&mut self, key: &str, fields: &[(&str, u64, bool)], have: Depth, now_ms: u64) -> bool {
        let known = self.photos.get(key);
        let fresh = known.is_none();
        let differs = |name: &str, d: u64| known.and_then(|e| e.fields.get(name)).is_none_or(|f| f.d != d);
        let changed: Vec<(String, u64, bool)> =
            fields.iter().filter(|(n, d, _)| differs(n, *d)).map(|(n, d, def)| (n.to_string(), *d, *def)).collect();
        let had = known.map(|e| e.have);
        if changed.is_empty() && !fresh && had == Some(have) {
            return false;
        }
        let mut stamps = Vec::with_capacity(changed.len());
        for (name, d, default) in changed {
            let first = self.photos.get(key).is_none_or(|e| !e.fields.contains_key(&name));
            let s = if first && default { Stamp::ZERO } else { self.stamp(now_ms) };
            stamps.push((name, FieldState { d, s }));
        }
        let e = self.photos.entry(key.to_string()).or_default();
        e.have = have;
        e.ghost = None;
        let wrote = !stamps.is_empty() || fresh;
        for (name, f) in stamps {
            e.fields.insert(name, f);
        }
        if wrote {
            self.touch_photo(key, None);
        }
        wrote
    }

    pub fn incoming_wins(&self, key: &str, field: &str, incoming: &Lww<Value>) -> bool {
        match self.photos.get(key).and_then(|e| e.fields.get(field)) {
            None => true,
            Some(mine) => match incoming.s.cmp(&mine.s) {
                std::cmp::Ordering::Greater => true,
                std::cmp::Ordering::Less => false,
                std::cmp::Ordering::Equal => crate::digest(&incoming.v) > mine.d,
            },
        }
    }

    pub fn accept_field(&mut self, key: &str, field: &str, d: u64, s: Stamp, from: &str, now_ms: u64) {
        if !ok_id(key) || !ok_id(field) || !self.clock.observe_at(s, now_ms) {
            return;
        }
        let e = self.photos.entry(key.to_string()).or_default();
        if e.fields.len() >= MAX_FIELDS && !e.fields.contains_key(field) {
            return;
        }
        e.fields.insert(field.to_string(), FieldState { d, s });
        self.touch_photo(key, Some(from));
    }

    pub fn merge_ghost(&mut self, key: &str, info: &Value, fields: &BTreeMap<String, Lww<Value>>, from: &str, now_ms: u64) -> bool {
        if !ok_id(key) {
            return false;
        }
        let mut taken = false;
        for (name, lww) in fields.iter().take(MAX_FIELDS) {
            if !ok_id(name) || lww.s.ahead_of(now_ms) || !self.incoming_wins(key, name, lww) {
                continue;
            }
            self.clock.observe_at(lww.s, now_ms);
            let e = self.photos.entry(key.to_string()).or_default();
            e.fields.insert(name.clone(), FieldState { d: crate::digest(&lww.v), s: lww.s });
            e.ghost.get_or_insert_with(Default::default).values.insert(name.clone(), lww.v.clone());
            taken = true;
        }
        let e = self.photos.entry(key.to_string()).or_default();
        let g = e.ghost.get_or_insert_with(Default::default);
        if g.info.is_null() && !info.is_null() {
            g.info = info.clone();
            taken = true;
        }
        if taken || e.seq == 0 {
            self.touch_photo(key, Some(from));
        }
        taken
    }

    pub fn adopt(&mut self, key: &str, digests: &[(&str, u64)], have: Depth) {
        let Some(e) = self.photos.get_mut(key) else { return };
        e.ghost = None;
        e.have = have;
        for (name, d) in digests {
            e.fields.entry(name.to_string()).or_default().d = *d;
        }
    }

    pub fn rekey(&mut self, old: &str, new: &str) -> bool {
        if old == new || !ok_id(new) {
            return false;
        }
        let mut moved = false;
        if let Some(o) = self.photos.remove(old) {
            moved = true;
            self.by_seq.remove(&o.seq);
            match self.photos.get_mut(new) {
                None => {
                    self.photos.insert(new.to_string(), PhotoEntry { seq: 0, via: None, ..o });
                }
                Some(n) => {
                    n.have = n.have.max(o.have);
                    for (name, f) in &o.fields {
                        if n.fields.get(name).is_some_and(|m| f.s <= m.s) {
                            continue;
                        }
                        n.fields.insert(name.clone(), *f);
                        match (&o.ghost, &mut n.ghost) {
                            (Some(og), Some(ng)) => {
                                if let Some(v) = og.values.get(name) {
                                    ng.values.insert(name.clone(), v.clone());
                                }
                            }
                            (None, Some(ng)) => {
                                ng.values.remove(name);
                            }
                            _ => {}
                        }
                    }
                    if let (Some(og), Some(ng)) = (&o.ghost, &mut n.ghost)
                        && ng.info.is_null()
                    {
                        ng.info = og.info.clone();
                    }
                }
            }
            if let Some(e) = self.photos.get_mut(new) {
                e.was = Some(old.to_string());
            }
            self.touch_photo(new, None);
        }
        let colls: Vec<String> = self.members.iter().filter(|(_, m)| m.contains_key(old)).map(|(c, _)| c.clone()).collect();
        for coll in colls {
            let Some(m) = self.members.get_mut(&coll) else { continue };
            let Some(o) = m.remove(old) else { continue };
            moved = true;
            self.by_seq.remove(&o.seq);
            let e = m.entry(new.to_string()).or_insert_with(|| MemberEntry { on: o.on.clone(), seq: 0, via: None });
            e.on.merge(&o.on);
            self.touch_member(&coll, new, None);
        }
        for c in self.cursors.values_mut() {
            let stale: Vec<Ref> = c.resend.iter().filter(|r| matches!(r, Ref::Photo(k) | Ref::Member(_, k) if k == old)).cloned().collect();
            for r in stale {
                c.resend.remove(&r);
                c.resend.insert(match r {
                    Ref::Member(coll, _) => Ref::Member(coll, new.to_string()),
                    _ => Ref::Photo(new.to_string()),
                });
            }
        }
        moved
    }

    pub fn ghosts(&self) -> impl Iterator<Item = &String> {
        self.photos.iter().filter(|(_, e)| e.ghost.is_some()).map(|(k, _)| k)
    }

    pub fn set_have(&mut self, key: &str, have: Depth) {
        if let Some(e) = self.photos.get_mut(key) {
            e.have = have;
        }
    }

    pub fn depth_wanted(&self, key: &str) -> Depth {
        let me = self.device.as_str();
        self.collections_of(key).map(|c| c.depth_for(me)).max().unwrap_or(Depth::None)
    }

    pub fn may_fetch(&self, peer: &str, key: &str, depth: Depth) -> bool {
        self.in_group_with(peer) && self.collections_of(key).any(|c| !c.is_immich() && c.may_fetch(peer, depth))
    }

    pub fn depth_from_peers(&self, key: &str) -> Depth {
        let me = self.device.as_str();
        self.collections_of(key).filter(|c| !c.is_immich()).map(|c| c.depth_for(me)).max().unwrap_or(Depth::None)
    }

    pub fn tells(&self, peer: &str, r: &Ref) -> bool {
        let Some(g) = &self.group else { return false };
        if !g.has(peer) && !(matches!(r, Ref::Group) && g.devices.contains_key(peer)) {
            return false;
        }
        match r {
            Ref::Group => true,
            Ref::Coll(id) => self.collection(id).is_some_and(|c| !self.is_private(c) && c.listed_for(peer, g.mode)),
            Ref::Member(coll, _) => self.collection(coll).is_some_and(|c| !c.is_immich() && c.shares_with(peer)),
            Ref::Photo(key) => self.collections_of(key).any(|c| !self.is_private(c) && c.shares_with(peer)),
        }
    }

    fn seq_of(&self, r: &Ref) -> Option<(u64, Option<&str>)> {
        match r {
            Ref::Group => self.group.as_ref().map(|_| (self.group_seq, self.group_via.as_deref())),
            Ref::Coll(id) => self.collections.get(id).map(|e| (e.seq, e.via.as_deref())),
            Ref::Member(c, k) => self.members.get(c).and_then(|m| m.get(k)).map(|e| (e.seq, e.via.as_deref())),
            Ref::Photo(k) => self.photos.get(k).map(|e| (e.seq, e.via.as_deref())),
        }
    }

    pub fn outgoing(&self, peer: &str, limit: usize) -> Outgoing {
        let empty = Cursor::default();
        let cur = self.cursors.get(peer).unwrap_or(&empty);
        let mut out = Outgoing { upto: cur.acked, ..Default::default() };
        for r in &cur.resend {
            if out.refs.len() >= limit {
                out.more = true;
                return out;
            }
            out.resent.push(r.clone());
            if self.seq_of(r).is_some() && self.tells(peer, r) {
                out.refs.push(r.clone());
            }
        }
        for (seq, r) in self.by_seq.range(cur.acked.saturating_add(1)..) {
            if out.refs.len() >= limit {
                out.more = true;
                return out;
            }
            out.upto = *seq;
            if cur.resend.contains(r) {
                continue;
            }
            let via = self.seq_of(r).and_then(|(_, via)| via);
            if via != Some(peer) && self.tells(peer, r) {
                out.refs.push(r.clone());
            }
        }
        out
    }

    pub fn confirmed(&mut self, peer: &str, out: &Outgoing) {
        let c = self.cursors.entry(peer.to_string()).or_default();
        c.acked = c.acked.max(out.upto);
        for r in &out.resent {
            c.resend.remove(r);
        }
    }

    pub fn has_outgoing(&self, peer: &str) -> bool {
        !self.outgoing(peer, 1).refs.is_empty()
    }

    pub fn owes(&self, peer: &str, key: &str) -> bool {
        let r = Ref::Photo(key.to_string());
        let Some((seq, via)) = self.seq_of(&r) else { return false };
        let c = self.cursors.get(peer);
        c.is_some_and(|c| c.resend.contains(&r)) || (seq > c.map_or(0, |c| c.acked) && via != Some(peer))
    }

    pub fn photo_ahead(&self, key: &str) -> bool {
        let r = Ref::Photo(key.to_string());
        let Some((seq, via)) = self.seq_of(&r) else { return false };
        self.cursors.iter().any(|(d, c)| {
            let waiting = c.resend.contains(&r) || (seq > c.acked && via != Some(d.as_str()));
            waiting && self.tells(d, &r)
        })
    }

    pub fn collection_ahead(&self, id: &str) -> bool {
        self.members_of(id).any(|k| self.photo_ahead(k))
    }

    pub fn item(&self, r: &Ref, record: impl FnOnce(&str) -> Option<(Value, BTreeMap<String, Value>)>) -> Option<Item> {
        match r {
            Ref::Group => self.group.clone().map(Item::Group),
            Ref::Coll(id) => self.collection(id).cloned().map(Item::Coll),
            Ref::Member(coll, key) => {
                let e = self.members.get(coll)?.get(key)?;
                Some(Item::Member { coll: coll.clone(), key: key.clone(), on: e.on.clone() })
            }
            Ref::Photo(key) => {
                let e = self.photos.get(key)?;
                let (info, values) = match &e.ghost {
                    Some(g) => (g.info.clone(), g.values.clone()),
                    None => record(key)?,
                };
                let fields = values.into_iter().filter_map(|(name, v)| e.fields.get(&name).map(|f| (name, Lww::new(v, f.s)))).collect();
                Some(Item::Photo { key: key.clone(), info, fields, here: e.have })
            }
        }
    }

    pub fn reset(&mut self) {
        let device = std::mem::take(&mut self.device);
        let clock = self.clock.clone();
        let private_immich = std::mem::take(&mut self.private_immich);
        *self = Replica { device, clock, private_immich, ..Default::default() };
    }
}

#[cfg(test)]
mod tests;
