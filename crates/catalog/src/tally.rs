//! Incremental smart-album & filter membership counts (`AlbumTally`, `FilterTally`).
//! Tracks touched photos up to `MAX_FOLLOWED`; larger/structural edits fall back to full recount.

use std::collections::{HashMap, HashSet};

use crate::query::Filter;
use crate::rules::{AlbumPass, MAX_ALBUM_DEPTH};
use crate::{Album, AlbumId, Aspects, Catalog, PhotoId};

const MAX_FOLLOWED: usize = 256;
/// Bitset threshold: switch to `HashSet` when `words > len * WORDS_A_MEMBER + WORDS_TO_START`.
const WORDS_A_MEMBER: usize = 4;
const WORDS_TO_START: usize = 1024;

#[derive(Clone, Debug)]
pub(crate) enum Members {
    Bits {
        words: Vec<u64>,
        len: usize,
    },
    Set(HashSet<PhotoId>),
}

impl Members {
    fn none() -> Members {
        Members::Bits { words: Vec::new(), len: 0 }
    }

    fn of_ids(ids: &[PhotoId]) -> Members {
        let Some(top) = ids.iter().map(|id| id.0).max() else { return Members::none() };
        match usize::try_from(top / 64 + 1) {
            Ok(needed) if needed <= ids.len().saturating_mul(WORDS_A_MEMBER).saturating_add(WORDS_TO_START) => {
                let mut words = vec![0u64; needed];
                let mut len = 0usize;
                for id in ids {
                    let bit = 1u64 << (id.0 % 64);
                    if let Some(word) = usize::try_from(id.0 / 64).ok().and_then(|at| words.get_mut(at))
                        && *word & bit == 0
                    {
                        *word |= bit;
                        len += 1;
                    }
                }
                Members::Bits { words, len }
            }
            _ => Members::Set(ids.iter().copied().collect()),
        }
    }

    fn len(&self) -> usize {
        match self {
            Members::Bits { len, .. } => *len,
            Members::Set(set) => set.len(),
        }
    }

    pub(crate) fn holds(&self, id: PhotoId) -> bool {
        match self {
            Members::Bits { words, .. } => {
                usize::try_from(id.0 / 64).ok().and_then(|at| words.get(at)).is_some_and(|word| word & (1u64 << (id.0 % 64)) != 0)
            }
            Members::Set(set) => set.contains(&id),
        }
    }

    fn set(&mut self, id: PhotoId, held: bool) {
        if let Members::Bits { words, len } = self {
            let bit = 1u64 << (id.0 % 64);
            match usize::try_from(id.0 / 64) {
                Ok(at) if at < words.len() => {
                    if let Some(word) = words.get_mut(at) {
                        match (*word & bit != 0, held) {
                            (false, true) => {
                                *word |= bit;
                                *len = len.saturating_add(1);
                            }
                            (true, false) => {
                                *word &= !bit;
                                *len = len.saturating_sub(1);
                            }
                            _ => {}
                        }
                    }
                    return;
                }
                _ if !held => return,
                Ok(at) if at < len.saturating_mul(WORDS_A_MEMBER).saturating_add(WORDS_TO_START) => {
                    words.resize(at + 1, 0);
                    if let Some(word) = words.get_mut(at) {
                        *word |= bit;
                        *len = len.saturating_add(1);
                    }
                    return;
                }
                _ => {
                    let ids = words
                        .iter()
                        .enumerate()
                        .flat_map(|(at, word)| (0..64u64).filter(move |b| word & (1u64 << b) != 0).map(move |b| PhotoId(at as u64 * 64 + b)));
                    *self = Members::Set(ids.collect());
                }
            }
        }
        if let Members::Set(set) = self {
            if held {
                set.insert(id);
            } else {
                set.remove(&id);
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct AlbumTally {
    revision: u64,
    /// The plug-in number fields' setting the counts were made under ([`crate::rules::numeric_fields_generation`]).
    generation: u64,
    counts: HashMap<AlbumId, usize>,
    members: HashMap<AlbumId, Members>,
}

impl AlbumTally {
    /// Count all albums; smart albums are evaluated shortest dependency chain first via `AlbumPass`
    /// (cyclic or > `MAX_ALBUM_DEPTH` chains fall back to direct evaluation).
    pub fn of(cat: &Catalog) -> AlbumTally {
        let heights = chain_heights(cat);
        let height_of = |id: AlbumId| heights.get(&id).copied().flatten().filter(|h| *h <= MAX_ALBUM_DEPTH);
        let mut smart: Vec<AlbumId> = cat.albums().filter(|a| a.is_smart()).map(|a| a.id).collect();
        smart.sort_by_key(|id| height_of(*id).unwrap_or(usize::MAX));
        let held_by = |id: AlbumId| {
            let mut held = Members::none();
            let holds = cat.album_test(id);
            for p in cat.photos().filter(|p| holds(p)) {
                held.set(p.id, true);
            }
            held
        };

        let mut counts = HashMap::new();
        let mut members = HashMap::new();
        let split = smart.partition_point(|id| height_of(*id).is_some());
        let (with_height, without) = smart.split_at(split);
        let pass = AlbumPass::begin();
        for id in with_height {
            let held = held_by(*id);
            counts.insert(*id, held.len());
            if let Some(height) = height_of(*id) {
                pass.remember(*id, height, held);
            }
        }
        members.extend(pass.finish());
        for id in without {
            let held = held_by(*id);
            counts.insert(*id, held.len());
            members.insert(*id, held);
        }
        for album in cat.albums().filter(|a| !a.is_smart() && !a.folder) {
            counts.insert(album.id, cat.album_count(album.id));
        }
        AlbumTally { revision: cat.revision, generation: crate::rules::numeric_fields_generation(), counts, members }
    }

    pub fn counts(&self) -> &HashMap<AlbumId, usize> {
        &self.counts
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Incremental update for `cat` if <= `MAX_FOLLOWED` photos changed; returns `false` if full `of()` needed.
    pub fn update(&mut self, cat: &Catalog) -> bool {
        // (rules on a plug-in field are read another way once the engine says it holds numbers, with no op: not followed)
        if self.generation != crate::rules::numeric_fields_generation() {
            return false;
        }
        if self.revision == cat.revision {
            return true;
        }
        match (cat.touched_since(self.revision), cat.aspects_since(self.revision)) {
            (Some(touched), Some(changed)) if touched.len() <= MAX_FOLLOWED => {
                self.follow(cat, &touched, changed);
                true
            }
            _ => false,
        }
    }

    fn follow(&mut self, cat: &Catalog, touched: &[PhotoId], changed: Aspects) {
        for (album, held) in &mut self.members {
            let holds = cat.album_test(*album);
            for id in touched {
                held.set(*id, cat.photo(*id).is_some_and(|p| holds(p)));
            }
            self.counts.insert(*album, held.len());
        }
        if changed.any_of(Aspects::PRESENCE) {
            for album in cat.albums().filter(|a| !a.is_smart() && !a.folder) {
                self.counts.insert(album.id, cat.album_count(album.id));
            }
        }
        self.revision = cat.revision;
    }
}

/// Incremental count for a single `Filter` (must depend only on per-photo state, not library-wide cutoffs or clock).
#[derive(Clone, Debug)]
pub struct FilterTally {
    revision: u64,
    /// As [`AlbumTally`]'s: the setting of the plug-in number fields the count was made under.
    generation: u64,
    members: Members,
}

impl FilterTally {
    pub fn of(cat: &Catalog, filter: &Filter) -> FilterTally {
        let prepared = filter.prepare(cat);
        let mut members = Members::none();
        for p in cat.photos().filter(|p| filter.matches_in(p, cat, &prepared)) {
            members.set(p.id, true);
        }
        FilterTally { revision: cat.revision, generation: crate::rules::numeric_fields_generation(), members }
    }

    pub fn from_matching(revision: u64, matching: &[PhotoId]) -> FilterTally {
        FilterTally { revision, generation: crate::rules::numeric_fields_generation(), members: Members::of_ids(matching) }
    }

    pub fn len(&self) -> usize {
        self.members.len()
    }

    pub fn is_empty(&self) -> bool {
        self.members.len() == 0
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Incremental update for `cat` if <= `MAX_FOLLOWED` photos changed; returns `false` if full `of()` needed.
    pub fn update(&mut self, cat: &Catalog, filter: &Filter) -> bool {
        if self.generation != crate::rules::numeric_fields_generation() {
            return false;
        }
        if self.revision == cat.revision {
            return true;
        }
        let Some(touched) = cat.touched_since(self.revision).filter(|touched| touched.len() <= MAX_FOLLOWED) else { return false };
        let prepared = filter.prepare_one(cat);
        for id in touched {
            self.members.set(id, cat.photo(id).is_some_and(|p| filter.matches_in(p, cat, &prepared)));
        }
        self.revision = cat.revision;
        true
    }
}

/// Max smart-album dependency chain length, or `None` if cyclic.
fn chain_heights(cat: &Catalog) -> HashMap<AlbumId, Option<usize>> {
    struct Frame {
        id: AlbumId,
        tests: Vec<AlbumId>,
        next: usize,
        tallest: usize,
        loops: bool,
    }
    // (a smart album that tests a collection set tests the smart albums inside it: a set is no step of evaluation, but
    // what it holds is)
    let tests = |id: AlbumId| -> Vec<AlbumId> {
        let tested = cat.album(id).and_then(|a| a.smart.as_deref()).map(Filter::albums_tested).unwrap_or_default();
        let mut out = Vec::new();
        for t in tested {
            match cat.album(t) {
                Some(a) if a.is_smart() => out.push(t),
                Some(a) if a.folder => out.extend(cat.folder_collections(t).iter().copied().filter(|c| cat.album(*c).is_some_and(Album::is_smart))),
                _ => {}
            }
        }
        out
    };
    let frame = |id: AlbumId| Frame { id, tests: tests(id), next: 0, tallest: 0, loops: false };
    let mut done: HashMap<AlbumId, Option<usize>> = HashMap::new();
    let mut open: HashSet<AlbumId> = HashSet::new();
    for root in cat.albums().filter(|a| a.is_smart()).map(|a| a.id) {
        if done.contains_key(&root) {
            continue;
        }
        open.insert(root);
        let mut stack = vec![frame(root)];
        while let Some(top) = stack.last_mut() {
            if let Some(&kid) = top.tests.get(top.next) {
                top.next += 1;
                match done.get(&kid) {
                    Some(Some(h)) => top.tallest = top.tallest.max(*h),
                    Some(None) => top.loops = true,
                    None if open.contains(&kid) => top.loops = true,
                    None => {
                        open.insert(kid);
                        stack.push(frame(kid));
                    }
                }
            } else if let Some(finished) = stack.pop() {
                open.remove(&finished.id);
                let height = (!finished.loops).then_some(finished.tallest + 1);
                done.insert(finished.id, height);
                if let Some(parent) = stack.last_mut() {
                    match height {
                        Some(h) => parent.tallest = parent.tallest.max(h),
                        None => parent.loops = true,
                    }
                }
            }
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(m: &Members, of: &[u64]) -> Vec<u64> {
        of.iter().copied().filter(|id| m.holds(PhotoId(*id))).collect()
    }

    #[test]
    fn members_are_kept_as_bits_at_the_edges_of_a_word_and_past_the_end() {
        let mut m = Members::none();
        let probe = [0, 1, 63, 64, 65, 127, 128, 5000];
        assert!(ids(&m, &probe).is_empty() && m.len() == 0);
        for id in [0, 63, 64, 5000] {
            m.set(PhotoId(id), true);
        }
        assert_eq!((ids(&m, &probe), m.len()), (vec![0, 63, 64, 5000], 4));
        // put in twice, taken out twice, taken out where nothing is, far past the end: counted once each way
        m.set(PhotoId(63), true);
        m.set(PhotoId(64), false);
        m.set(PhotoId(64), false);
        m.set(PhotoId(1), false);
        m.set(PhotoId(900_000), false);
        assert_eq!((ids(&m, &probe), m.len()), (vec![0, 63, 5000], 3));
        assert!(matches!(m, Members::Bits { .. }));
    }

    #[test]
    fn photo_ids_far_apart_are_kept_as_a_set_in_proportion_to_the_photos_held() {
        // one photo with an id in the thousands of millions: no bit for every id up to it
        let mut m = Members::none();
        for id in [3, 70, 9_000_000_000] {
            m.set(PhotoId(id), true);
        }
        assert!(matches!(m, Members::Set(_)), "a set once the ids are too far apart for bits");
        assert_eq!((ids(&m, &[3, 70, 71, 9_000_000_000, u64::MAX]), m.len()), (vec![3, 70, 9_000_000_000], 3));
        m.set(PhotoId(u64::MAX), true);
        m.set(PhotoId(3), false);
        assert_eq!((ids(&m, &[3, 70, 9_000_000_000, u64::MAX]), m.len()), (vec![70, 9_000_000_000, u64::MAX], 3));
        // an album of many photos with ids counting up stays bits, however many
        let mut dense = Members::none();
        for id in 1..=200_000u64 {
            dense.set(PhotoId(id), true);
        }
        assert!(matches!(&dense, Members::Bits { words, .. } if words.len() <= 200_000 / 64 + 1));
        assert_eq!(dense.len(), 200_000);
    }

    #[test]
    fn photos_listed_in_any_order_are_kept_as_bits_when_their_ids_are_close_and_as_a_set_when_not() {
        // a list in sort order starts anywhere: newest first has the largest id first
        let listed: Vec<PhotoId> = (1..=200_000u64).rev().map(PhotoId).collect();
        let tally = FilterTally::from_matching(7, &listed);
        assert_eq!((tally.len(), tally.revision()), (200_000, 7));
        assert!(matches!(&tally.members, Members::Bits { words, .. } if words.len() <= 200_000 / 64 + 1));
        assert!(tally.members.holds(PhotoId(1)) && tally.members.holds(PhotoId(200_000)) && !tally.members.holds(PhotoId(200_001)));
        let far = FilterTally::from_matching(7, &[PhotoId(9_000_000_000), PhotoId(3)]);
        assert!(matches!(far.members, Members::Set(_)));
        assert_eq!(far.len(), 2);
        assert!(FilterTally::from_matching(7, &[]).is_empty());
    }

    /// A catalog of photos with the given ids, none rated.
    fn catalog_of(ids: &[u64]) -> Catalog {
        let mut cat = Catalog::new();
        for id in ids {
            let p = crate::Photo::new(
                PhotoId(*id),
                crate::Source::File { path: format!("/p/{id}.jpg") },
                &format!("{id}.jpg"),
                "JPEG",
                60,
                40,
                "2026-01-01",
            );
            cat.apply(crate::Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        cat
    }

    /// The photos rated three stars or more.
    fn rated() -> Filter {
        Filter { rating: 3, ..Default::default() }
    }

    fn rate(cat: &mut Catalog, id: u64, rating: u8) {
        cat.apply(crate::Op::SetRating { id: PhotoId(id), rating }).unwrap();
    }

    #[test]
    fn a_filter_tally_follows_photos_added_changed_and_removed() {
        let mut cat = catalog_of(&[1, 2, 3, 4]);
        let mut tally = FilterTally::of(&cat, &rated());
        assert_eq!((tally.len(), tally.revision()), (0, cat.revision));
        rate(&mut cat, 1, 5);
        rate(&mut cat, 2, 4);
        let added = crate::Photo::new(PhotoId(5), crate::Source::File { path: "/p/5.jpg".into() }, "5.jpg", "JPEG", 60, 40, "2026-01-01");
        cat.apply(crate::Op::AddPhoto { photo: Box::new(crate::Photo { rating: 5, ..added }) }).unwrap();
        assert!(tally.update(&cat, &rated()));
        assert_eq!((tally.len(), tally.revision()), (3, cat.revision));
        assert!(tally.members.holds(PhotoId(1)) && tally.members.holds(PhotoId(2)) && tally.members.holds(PhotoId(5)));
        // one stops matching, one is removed: both leave
        rate(&mut cat, 1, 0);
        cat.apply(crate::Op::RemovePhoto { id: PhotoId(5) }).unwrap();
        assert!(tally.update(&cat, &rated()));
        assert_eq!((tally.len(), tally.revision()), (1, cat.revision));
        assert!(tally.members.holds(PhotoId(2)) && !tally.members.holds(PhotoId(1)) && !tally.members.holds(PhotoId(5)));
        // nothing changed: true, nothing asked
        assert!(tally.update(&cat, &rated()));
        assert_eq!(tally.len(), 1);
    }

    /// An edit that touched more than [`MAX_FOLLOWED`] photos, or one that is not remembered, leaves the tally as it
    /// was (and says so), to be counted again with [`FilterTally::of`].
    #[test]
    fn a_filter_tally_that_cannot_follow_an_edit_is_left_untouched() {
        let ids: Vec<u64> = (1..=300).collect();
        let mut cat = catalog_of(&ids);
        let mut tally = FilterTally::of(&cat, &rated());
        let counted_at = tally.revision();
        for id in 1..=(MAX_FOLLOWED as u64 + 1) {
            rate(&mut cat, id, 5);
        }
        assert!(!tally.update(&cat, &rated()), "more than {MAX_FOLLOWED} photos touched");
        assert_eq!((tally.len(), tally.revision()), (0, counted_at));
        assert_eq!(FilterTally::of(&cat, &rated()).len(), MAX_FOLLOWED + 1, "counted again, it is right");

        // an op that changes more than photos of its own is not followed photo by photo
        let mut tally = FilterTally::of(&cat, &rated());
        let counted_at = tally.revision();
        let album = cat.alloc_album_id();
        cat.apply(crate::Op::AddAlbum { album: Album::new(album, "Trip") }).unwrap();
        rate(&mut cat, 300, 5);
        assert!(!tally.update(&cat, &rated()), "touched_since is not known across an album change");
        assert_eq!((tally.len(), tally.revision()), (MAX_FOLLOWED + 1, counted_at));
    }

    /// A tally made by [`FilterTally::from_matching`] over close ids is bits; a photo far away that starts matching
    /// turns it into a set, and is held.
    #[test]
    fn a_filter_tally_of_bits_becomes_a_set_when_a_far_photo_matches() {
        let mut cat = catalog_of(&[1, 2, 3]);
        rate(&mut cat, 1, 5);
        let mut tally = FilterTally::from_matching(cat.revision, &[PhotoId(1)]);
        assert!(matches!(tally.members, Members::Bits { .. }));
        let far =
            crate::Photo::new(PhotoId(9_000_000_000), crate::Source::File { path: "/p/far.jpg".into() }, "far.jpg", "JPEG", 60, 40, "2026-01-01");
        cat.apply(crate::Op::AddPhoto { photo: Box::new(crate::Photo { rating: 5, ..far }) }).unwrap();
        assert!(tally.update(&cat, &rated()));
        assert!(matches!(tally.members, Members::Set(_)), "ids too far apart for bits");
        assert_eq!((tally.len(), tally.revision()), (2, cat.revision));
        assert!(tally.members.holds(PhotoId(1)) && tally.members.holds(PhotoId(9_000_000_000)) && !tally.members.holds(PhotoId(2)));
    }
}
