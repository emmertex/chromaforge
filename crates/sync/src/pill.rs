use serde::{Deserialize, Serialize};

use crate::model::{Collection, Grant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Location {
    Local,
    Remote,
    Immich,
    Equal,
}

impl Location {
    pub fn letter(self) -> char {
        match self {
            Location::Local => 'L',
            Location::Remote => 'R',
            Location::Immich => 'I',
            Location::Equal => 'E',
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Depth {
    #[default]
    None,
    /// A thumbnail (small preview, 512 px) travels; the owner keeps the original.
    Thumb,
    Preview,
    Full,
}

impl Depth {
    /// Every depth above `None`, shallowest first: the levels a device can hold (or lack) of a photo.
    /// A new depth goes here and in [`Depth::level`], and counts built on them follow.
    pub const LEVELS: [Depth; 3] = [Depth::Thumb, Depth::Preview, Depth::Full];

    /// Where this depth is in [`Depth::LEVELS`] (`None` is not a level).
    pub fn level(self) -> Option<usize> {
        match self {
            Depth::None => None,
            Depth::Thumb => Some(0),
            Depth::Preview => Some(1),
            Depth::Full => Some(2),
        }
    }

    pub fn letter(self) -> char {
        match self {
            Depth::None => 'N',
            Depth::Thumb => 'T',
            Depth::Preview => 'P',
            Depth::Full => 'F',
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    #[default]
    Synced,
    LocalAhead,
    RemoteAhead,
}

impl Status {
    pub fn arrow(self) -> Option<char> {
        match self {
            Status::Synced => None,
            Status::LocalAhead => Some('↑'),
            Status::RemoteAhead => Some('↓'),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pill {
    pub location: Location,
    pub depth: Depth,
    pub status: Status,
    pub syncing: bool,
}

impl Pill {
    pub fn letters(&self) -> String {
        [self.location.letter(), self.depth.letter()].iter().collect()
    }
    pub fn text(&self) -> String {
        match self.status.arrow() {
            Some(a) => format!("{} {a}", self.letters()),
            None => self.letters(),
        }
    }
}

pub fn of_collection(c: &Collection, me: &str) -> (Location, Depth) {
    if c.is_immich() {
        return (Location::Immich, c.take_of(me).depth());
    }
    if c.owner == me {
        return match c.grant.v {
            Grant::None => (Location::Local, Depth::None),
            Grant::Preview => (Location::Local, Depth::Preview),
            Grant::Serve => (Location::Local, Depth::Full),
            Grant::Sync => (Location::Equal, Depth::Full),
        };
    }
    let take = c.take_of(me);
    let location = if take == crate::model::Take::FullSync { Location::Equal } else { Location::Remote };
    (location, take.depth())
}

pub fn of_photo<'a>(collections: impl Iterator<Item = &'a Collection>, me: &str) -> Option<(Location, Depth)> {
    let mut best: Option<(Location, Depth)> = None;
    for c in collections.filter(|c| !c.gone()) {
        let p = of_collection(c, me);
        if best.is_none_or(|b| p.1 > b.1) {
            best = Some(p);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{Lww, Stamp};
    use crate::model::{CollectionKind, Take};

    #[test]
    fn the_levels_are_every_depth_above_none_in_order() {
        assert_eq!(Depth::None.level(), None);
        for (i, d) in Depth::LEVELS.iter().enumerate() {
            assert_eq!(d.level(), Some(i));
            assert!(*d > Depth::None);
        }
        assert!(Depth::LEVELS.windows(2).all(|w| w[0] < w[1]), "shallowest first");
        assert_eq!(Depth::LEVELS, [Depth::Thumb, Depth::Preview, Depth::Full], "a thumbnail sits between nothing and a preview");
        assert_eq!(Depth::LEVELS.map(Depth::letter), ['T', 'P', 'F']);
    }

    /// Replica files and wire messages name depths in camelCase: the names written before the
    /// thumbnail level read as they did, and the new one is `thumb`.
    #[test]
    fn depths_keep_their_names_and_the_new_one_is_thumb() {
        for (d, name) in [(Depth::None, "none"), (Depth::Thumb, "thumb"), (Depth::Preview, "preview"), (Depth::Full, "full")] {
            assert_eq!(serde_json::to_value(d).unwrap(), serde_json::json!(name));
            assert_eq!(serde_json::from_value::<Depth>(serde_json::json!(name)).unwrap(), d);
        }
    }

    fn coll(owner: &str, grant: Grant) -> Collection {
        Collection::new("c", owner, CollectionKind::Album, "Trip", None, grant, Stamp::ZERO)
    }

    #[test]
    fn letters_follow_who_owns_and_what_is_taken() {
        assert_eq!(of_collection(&coll("me", Grant::None), "me"), (Location::Local, Depth::None));
        assert_eq!(of_collection(&coll("me", Grant::Preview), "me"), (Location::Local, Depth::Preview));
        assert_eq!(of_collection(&coll("me", Grant::Serve), "me"), (Location::Local, Depth::Full));
        assert_eq!(of_collection(&coll("me", Grant::Sync), "me"), (Location::Equal, Depth::Full));
        let mut c = coll("other", Grant::Sync);
        assert_eq!(of_collection(&c, "me"), (Location::Remote, Depth::None));
        c.takes.insert("me".into(), Lww::new(Take::Thumbnails, Stamp::ZERO));
        assert_eq!(of_collection(&c, "me"), (Location::Remote, Depth::Thumb));
        c.takes.insert("me".into(), Lww::new(Take::Previews, Stamp::ZERO));
        assert_eq!(of_collection(&c, "me"), (Location::Remote, Depth::Preview));
        c.takes.insert("me".into(), Lww::new(Take::FullQuality, Stamp::ZERO));
        assert_eq!(of_collection(&c, "me"), (Location::Remote, Depth::Full));
        c.takes.insert("me".into(), Lww::new(Take::FullSync, Stamp::ZERO));
        assert_eq!(of_collection(&c, "me"), (Location::Equal, Depth::Full));
        let mut i = coll("immich:home", Grant::Sync);
        i.takes.insert("me".into(), Lww::new(Take::Previews, Stamp::ZERO));
        assert_eq!(of_collection(&i, "me"), (Location::Immich, Depth::Preview));
    }

    #[test]
    fn a_pill_reads_as_letters_and_an_arrow() {
        let p = Pill { location: Location::Remote, depth: Depth::Full, status: Status::RemoteAhead, syncing: true };
        assert_eq!(p.text(), "RF ↓");
        assert_eq!(Pill { status: Status::Synced, ..p }.text(), "RF");
        assert_eq!(Pill { status: Status::LocalAhead, location: Location::Local, depth: Depth::Preview, syncing: false }.text(), "LP ↑");
    }

    #[test]
    fn a_photo_shows_the_collection_that_syncs_most_of_it() {
        let a = coll("me", Grant::Preview);
        let b = coll("me", Grant::Sync);
        assert_eq!(of_photo([&a, &b].into_iter(), "me"), Some((Location::Equal, Depth::Full)));
        assert_eq!(of_photo(std::iter::empty(), "me"), None);
    }
}
