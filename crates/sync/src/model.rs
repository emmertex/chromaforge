use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::clock::{Lww, Stamp};
use crate::pill::Depth;

pub const IMMICH_OWNER: &str = "immich:";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    Catalogue,
    Collections,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Grant {
    #[default]
    None,
    Preview,
    Serve,
    Sync,
}

impl Grant {
    pub const ALL: [Grant; 4] = [Grant::None, Grant::Preview, Grant::Serve, Grant::Sync];
    pub fn id(self) -> &'static str {
        match self {
            Grant::None => "none",
            Grant::Preview => "preview",
            Grant::Serve => "serve",
            Grant::Sync => "sync",
        }
    }
    pub fn parse(s: &str) -> Option<Grant> {
        Grant::ALL.into_iter().find(|g| g.id() == s)
    }
    pub fn most(self) -> Take {
        match self {
            Grant::None => Take::None,
            Grant::Preview => Take::Previews,
            Grant::Serve => Take::FullQuality,
            Grant::Sync => Take::FullSync,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Take {
    #[default]
    None,
    /// Small previews (thumbnails); edits made on them go back.
    Thumbnails,
    Previews,
    FullQuality,
    FullSync,
}

impl Take {
    pub const ALL: [Take; 5] = [Take::None, Take::Thumbnails, Take::Previews, Take::FullQuality, Take::FullSync];
    pub fn id(self) -> &'static str {
        match self {
            Take::None => "none",
            Take::Thumbnails => "thumbnails",
            Take::Previews => "previews",
            Take::FullQuality => "fullQuality",
            Take::FullSync => "fullSync",
        }
    }
    pub fn parse(s: &str) -> Option<Take> {
        Take::ALL.into_iter().find(|t| t.id() == s)
    }
    pub fn within(self, grant: Grant) -> Take {
        self.min(grant.most())
    }
    pub fn depth(self) -> Depth {
        match self {
            Take::None => Depth::None,
            Take::Thumbnails => Depth::Thumb,
            Take::Previews => Depth::Preview,
            Take::FullQuality | Take::FullSync => Depth::Full,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CollectionKind {
    #[default]
    Album,
    Set,
    Unfiled,
    CameraRoll,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionMeta {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImmichRef {
    pub account: String,
    pub album: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Collection {
    pub id: String,
    pub owner: String,
    #[serde(default)]
    pub kind: CollectionKind,
    pub meta: Lww<CollectionMeta>,
    pub grant: Lww<Grant>,
    #[serde(default)]
    pub takes: BTreeMap<String, Lww<Take>>,
    #[serde(default)]
    pub deleted: Lww<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub immich: Option<ImmichRef>,
}

pub const MAX_DEVICES: usize = 64;
pub const MAX_NAME: usize = 200;

impl Collection {
    pub fn new(id: &str, owner: &str, kind: CollectionKind, name: &str, parent: Option<String>, grant: Grant, s: Stamp) -> Collection {
        Collection {
            id: id.to_string(),
            owner: owner.to_string(),
            kind,
            meta: Lww::new(CollectionMeta { name: clean(name), parent }, s),
            grant: Lww::new(grant, s),
            takes: BTreeMap::new(),
            deleted: Lww::new(false, Stamp::ZERO),
            immich: None,
        }
    }

    pub fn is_immich(&self) -> bool {
        self.owner.starts_with(IMMICH_OWNER)
    }

    pub fn gone(&self) -> bool {
        self.deleted.v
    }

    pub fn take_of(&self, device: &str) -> Take {
        if self.owner == device {
            return Take::FullSync;
        }
        self.takes.get(device).map_or(Take::None, |t| t.v).within(self.grant.v)
    }

    pub fn listed_for(&self, device: &str, mode: Mode) -> bool {
        self.owner == device || mode == Mode::Catalogue || self.grant.v != Grant::None || self.takes.contains_key(device)
    }

    pub fn shares_with(&self, device: &str) -> bool {
        !self.gone() && self.kind != CollectionKind::Set && (self.owner == device || self.take_of(device) != Take::None)
    }

    pub fn may_add(&self, device: &str) -> bool {
        if self.gone() || self.kind == CollectionKind::Set {
            return false;
        }
        if self.is_immich() {
            return self.take_of(device) != Take::None;
        }
        self.owner == device || self.take_of(device) == Take::FullSync
    }

    pub fn depth_for(&self, device: &str) -> Depth {
        if self.gone() || self.kind == CollectionKind::Set {
            Depth::None
        } else if self.owner == device {
            Depth::Full
        } else {
            self.take_of(device).depth()
        }
    }

    /// A device taking thumbnails may also be sent the smart preview of a photo it opens.
    pub fn may_fetch(&self, device: &str, depth: Depth) -> bool {
        depth != Depth::None && (self.depth_for(device) >= depth || (depth == Depth::Preview && self.depth_for(device) == Depth::Thumb))
    }

    pub fn merge(&mut self, other: &Collection) -> bool {
        if other.id != self.id {
            return false;
        }
        let mut changed = false;
        let mut meta = other.meta.clone();
        meta.v.name = clean(&meta.v.name);
        changed |= self.meta.merge(&meta);
        changed |= self.grant.merge(&other.grant);
        changed |= self.deleted.merge(&other.deleted);
        for (device, take) in other.takes.iter().take(MAX_DEVICES) {
            let room = self.takes.len() < MAX_DEVICES && device.len() <= 64;
            match self.takes.get_mut(device) {
                Some(mine) => changed |= mine.merge(take),
                None if room => {
                    self.takes.insert(device.clone(), take.clone());
                    changed = true;
                }
                None => {}
            }
        }
        let ok = |s: &str| s.len() <= 128 && !s.chars().any(char::is_control);
        if self.immich.is_none()
            && let Some(r) = other.immich.as_ref().filter(|r| ok(&r.account) && ok(&r.album) && !r.account.is_empty())
        {
            self.immich = Some(r.clone());
            changed = true;
        }
        changed
    }
}

pub fn clean(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(MAX_NAME).collect::<String>().trim().to_string()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub name: String,
    #[serde(default)]
    pub left: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub id: String,
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keeper: Option<String>,
    #[serde(default)]
    pub devices: BTreeMap<String, Lww<DeviceInfo>>,
}

impl Group {
    pub fn has(&self, device: &str) -> bool {
        self.devices.get(device).is_some_and(|d| !d.v.left)
    }

    pub fn members(&self) -> impl Iterator<Item = (&String, &DeviceInfo)> {
        self.devices.iter().filter(|(_, d)| !d.v.left).map(|(id, d)| (id, &d.v))
    }

    pub fn name_of(&self, device: &str) -> Option<&str> {
        self.devices.get(device).map(|d| d.v.name.as_str())
    }

    pub fn name_taken(&self, name: &str, except: &str) -> bool {
        let n = name.trim().to_lowercase();
        self.members().any(|(id, d)| id != except && d.name.trim().to_lowercase() == n)
    }

    pub fn merge(&mut self, other: &Group) -> bool {
        if other.id != self.id {
            return false;
        }
        let mut changed = false;
        for (id, info) in other.devices.iter().take(MAX_DEVICES) {
            let mut info = info.clone();
            info.v.name = clean(&info.v.name);
            let room = self.devices.len() < MAX_DEVICES && id.len() <= 64;
            match self.devices.get_mut(id) {
                Some(mine) => changed |= mine.merge(&info),
                None if room => {
                    self.devices.insert(id.clone(), info);
                    changed = true;
                }
                None => {}
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coll(grant: Grant) -> Collection {
        Collection::new("c", "owner", CollectionKind::Album, "Trip", None, grant, Stamp { t: 1, c: 0, d: 0 })
    }

    #[test]
    fn a_device_never_takes_more_than_the_owner_allows() {
        let mut c = coll(Grant::Preview);
        c.takes.insert("tablet".into(), Lww::new(Take::FullSync, Stamp { t: 2, c: 0, d: 0 }));
        assert_eq!(c.take_of("tablet"), Take::Previews);
        assert!(c.shares_with("tablet") && !c.may_add("tablet"));
        assert!(c.may_fetch("tablet", Depth::Preview) && !c.may_fetch("tablet", Depth::Full));
        c.grant = Lww::new(Grant::Sync, Stamp { t: 3, c: 0, d: 0 });
        assert_eq!(c.take_of("tablet"), Take::FullSync);
        assert!(c.may_add("tablet") && c.may_fetch("tablet", Depth::Full));
        c.grant = Lww::new(Grant::None, Stamp { t: 4, c: 0, d: 0 });
        assert!(!c.shares_with("tablet") && c.shares_with("owner"));
        assert!(!c.may_fetch("stranger", Depth::Preview));
    }

    /// Thumbnails sit between nothing and previews: a preview grant allows them, and a device that
    /// takes them may be sent thumbnails, and a preview of a photo it opens, but not originals.
    #[test]
    fn thumbnails_are_taken_below_previews() {
        assert_eq!(Take::ALL.map(Take::depth), [Depth::None, Depth::Thumb, Depth::Preview, Depth::Full, Depth::Full]);
        assert!(Take::ALL.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(Take::parse("thumbnails"), Some(Take::Thumbnails));
        assert_eq!(serde_json::to_value(Take::Thumbnails).unwrap(), serde_json::json!("thumbnails"));
        let mut c = coll(Grant::Preview);
        c.takes.insert("tablet".into(), Lww::new(Take::Thumbnails, Stamp { t: 2, c: 0, d: 0 }));
        assert_eq!(c.take_of("tablet"), Take::Thumbnails);
        assert_eq!(c.depth_for("tablet"), Depth::Thumb);
        assert!(c.may_fetch("tablet", Depth::Thumb) && c.may_fetch("tablet", Depth::Preview), "a photo it opens gets its preview");
        assert!(!c.may_fetch("tablet", Depth::Full));
        // a device that takes previews may also be sent the smaller file
        c.takes.insert("phone".into(), Lww::new(Take::Previews, Stamp { t: 2, c: 0, d: 0 }));
        assert!(c.may_fetch("phone", Depth::Thumb) && c.may_fetch("phone", Depth::Preview));
    }

    /// A take a peer writes is one of the five names; any other (the thumbnail level's spelled wrong, a
    /// number, nothing) is an error, never a panic or a guess.
    #[test]
    fn hostile_takes_are_errors() {
        for bad in ["thumbnail", "Thumbnails", "THUMBNAILS", "thumb", "", " thumbnails"] {
            assert_eq!(Take::parse(bad), None, "{bad:?}");
            assert!(serde_json::from_value::<Take>(serde_json::json!(bad)).is_err(), "{bad:?}");
        }
        for bad in [serde_json::json!(1), serde_json::json!(null), serde_json::json!(["thumbnails"]), serde_json::json!({"thumbnails": 1})] {
            assert!(serde_json::from_value::<Take>(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn serve_gives_originals_but_only_the_owner_adds() {
        let mut c = coll(Grant::Serve);
        c.takes.insert("laptop".into(), Lww::new(Take::FullSync, Stamp { t: 2, c: 0, d: 0 }));
        assert_eq!(c.take_of("laptop"), Take::FullQuality);
        assert!(c.may_fetch("laptop", Depth::Full) && !c.may_add("laptop") && c.may_add("owner"));
    }

    #[test]
    fn collections_are_listed_by_mode() {
        let c = coll(Grant::None);
        assert!(c.listed_for("tablet", Mode::Catalogue), "a shared catalogue lists every collection");
        assert!(!c.listed_for("tablet", Mode::Collections), "collections-only shows what was allowed");
        assert!(c.listed_for("owner", Mode::Collections));
        assert!(coll(Grant::Preview).listed_for("tablet", Mode::Collections));
    }

    #[test]
    fn merging_two_copies_gives_the_same_collection_both_ways() {
        let mut a = coll(Grant::Preview);
        let mut b = a.clone();
        a.meta = Lww::new(CollectionMeta { name: "Trip 2026".into(), parent: None }, Stamp { t: 5, c: 0, d: 1 });
        b.takes.insert("tablet".into(), Lww::new(Take::Previews, Stamp { t: 6, c: 0, d: 2 }));
        b.deleted = Lww::new(true, Stamp { t: 7, c: 0, d: 2 });
        let (a0, b0) = (a.clone(), b.clone());
        assert!(a.merge(&b0) && b.merge(&a0));
        assert_eq!(a, b);
        assert!(!a.merge(&b), "merging again changes nothing");
        assert!(!a.shares_with("tablet"), "a removed collection shares nothing");
    }

    #[test]
    fn device_names_are_unique_without_case() {
        let mut g = Group { id: "g".into(), mode: Mode::Collections, keeper: None, devices: BTreeMap::new() };
        g.devices.insert("a".into(), Lww::new(DeviceInfo { name: "Studio".into(), left: false }, Stamp::ZERO));
        g.devices.insert("b".into(), Lww::new(DeviceInfo { name: "Tablet".into(), left: true }, Stamp::ZERO));
        assert!(g.name_taken(" studio ", "c") && !g.name_taken("studio", "a"));
        assert!(!g.name_taken("Tablet", "c"), "a device that left frees its name");
    }

    #[test]
    fn hostile_collections_are_bounded() {
        let mut c = coll(Grant::Sync);
        let mut other = c.clone();
        for i in 0..1000 {
            other.takes.insert(format!("d{i}"), Lww::new(Take::FullSync, Stamp { t: 9, c: 0, d: 0 }));
        }
        other.meta = Lww::new(CollectionMeta { name: "x\u{0}".repeat(5000), parent: None }, Stamp { t: 9, c: 0, d: 0 });
        other.immich = Some(ImmichRef { account: "u".repeat(10_000), album: "a\u{0}".into() });
        c.merge(&other);
        assert!(c.takes.len() <= MAX_DEVICES);
        assert!(c.immich.is_none(), "an oversized Immich reference is dropped");
        assert!(c.meta.v.name.chars().count() <= MAX_NAME && !c.meta.v.name.contains('\u{0}'));
    }
}
