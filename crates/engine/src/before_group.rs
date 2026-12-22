//! The group codec of an import's before-images: whole [`Photo`] records packed together, up to
//! [`GROUP_MAX`] at a time, into a [`BeforeGroup`] (`lcc_catalog::imports`).
//!
//! The codec is here and not in the catalog because it compresses, and `lcc-catalog` has no zlib (`miniz_oxide` is
//! this crate's dependency already). The catalog holds the bytes without looking into them ([`Packed`]).
//!
//! **The bytes**: a JSON array of the photos' records, in the order of the group's ids, compressed as one zlib stream
//! (level 6). Neighbouring photos repeat each other's settings far more than a record repeats itself, which is why a
//! group is packed together and not photo by photo. The ids stand outside the packed bytes ([`BeforeGroup::photos`]),
//! in the same order, so whether a photo has a before-image, the counts and a cursor need no unpacking.
//!
//! **Unpacking is hostile input.** A stored group can be damaged, or made by hand, and what is read from it is later put
//! in the catalog. So, before anything of a group is used: the number of ids is checked first (at most [`GROUP_MAX`], at
//! least one, none twice); the size the bytes may unpack to is capped, by a number worked out from the ids' count and two
//! constants ([`UNPACKED_PER_PHOTO_MAX`], [`UNPACKED_GROUP_MAX`]), never from anything the packed bytes say about
//! themselves (a zip bomb stops at the cap, and nothing is allocated past it); the result must parse as a list of
//! records; and the list must hold exactly the group's photos in the group's order. Anything else is a typed
//! [`GroupError`], and nothing of the group is returned.
//!
//! A record is written as it is held: the settings inline, not by reference. (The checkpoint writes settings by reference
//! inside a scope that only it opens, `settings_ref::encode_scope`, which is per thread; packing is never called inside
//! it, and a group written that way would not unpack: a reference is [`GroupError::NotRecords`].)

use lcc_catalog::imports::{BeforeGroup, GROUP_MAX, Packed};
use lcc_catalog::{Photo, PhotoId};
use miniz_oxide::deflate::compress_to_vec_zlib;
use miniz_oxide::inflate::{TINFLStatus, decompress_to_vec_zlib_with_limit};

/// The most one photo's record may unpack to. Chosen well above what a record weighs (a synthetic record with a History
/// of 30 steps is 37 KB of JSON; a History of 200 full steps is estimated at a few MB; neither measured on a real library).
pub const UNPACKED_PER_PHOTO_MAX: usize = 16 << 20;

/// The most a group may unpack to, whatever the ids say: [`GROUP_MAX`] records of [`UNPACKED_PER_PHOTO_MAX`] would be
/// 800 MB, which is no way to read a value of a library file.
pub const UNPACKED_GROUP_MAX: usize = 128 << 20;

/// The compression level: what the size measured in the design was packed at.
const LEVEL: u8 = 6;

/// Why a group could not be packed, or could not be unpacked. Closed: nothing reads the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GroupError {
    /// More than [`GROUP_MAX`] photos for one group.
    #[error("a group holds at most {GROUP_MAX} photos")]
    TooManyPhotos,
    /// No photo: a group is never empty.
    #[error("a group holds at least one photo")]
    Empty,
    /// A photo twice (in a list to pack, or in a stored group's ids).
    #[error("photo {0:?} is in the group twice")]
    DuplicatePhoto(PhotoId),
    /// The photo asked for is not in the group.
    #[error("photo {0:?} is not in the group")]
    NotInGroup(PhotoId),
    /// The packed bytes are not a zlib stream, or are cut short or damaged.
    #[error("the packed bytes are not valid compressed data")]
    Inflate,
    /// The bytes unpack to more than the group may hold ([`unpacked_cap`]).
    #[error("the packed bytes unpack to more than a group of this size may hold")]
    TooLarge,
    /// The unpacked bytes are not a list of photo records.
    #[error("the packed bytes are not a list of photo records")]
    NotRecords,
    /// The records are not the group's photos, in the group's order.
    #[error("the records are not the photos the group names, in order")]
    IdsDiffer,
    /// A record could not be written as JSON.
    #[error("a record could not be written")]
    Unwritable,
}

/// The most that a group of `photos` photos may unpack to: [`UNPACKED_PER_PHOTO_MAX`] for each, and never more than
/// [`UNPACKED_GROUP_MAX`].
pub fn unpacked_cap(photos: usize) -> usize {
    photos.saturating_mul(UNPACKED_PER_PHOTO_MAX).min(UNPACKED_GROUP_MAX)
}

fn check_ids(ids: &[PhotoId]) -> Result<(), GroupError> {
    if ids.is_empty() {
        return Err(GroupError::Empty);
    }
    if ids.len() > GROUP_MAX {
        return Err(GroupError::TooManyPhotos);
    }
    let mut seen = std::collections::BTreeSet::new();
    match ids.iter().find(|id| !seen.insert(**id)) {
        Some(twice) => Err(GroupError::DuplicatePhoto(*twice)),
        None => Ok(()),
    }
}

/// Packs 1 to [`GROUP_MAX`] records, each of a different photo, into one group (the ids in the order given).
pub fn pack_group(photos: &[&Photo]) -> Result<BeforeGroup, GroupError> {
    let ids: Vec<PhotoId> = photos.iter().map(|p| p.id).collect();
    check_ids(&ids)?;
    let json = serde_json::to_vec(photos).map_err(|_| GroupError::Unwritable)?;
    // what is packed can always be unpacked
    if json.len() > unpacked_cap(ids.len()) {
        return Err(GroupError::TooLarge);
    }
    Ok(BeforeGroup { photos: ids, packed: Packed(compress_to_vec_zlib(&json, LEVEL)) })
}

/// A chunk's groups from a list of records: [`GROUP_MAX`] at a time in the order given, the last with what is left. No
/// record: no group. A photo twice in the list is an error (a photo has one before-image).
pub fn pack_groups(photos: &[&Photo]) -> Result<Vec<BeforeGroup>, GroupError> {
    let mut seen = std::collections::BTreeSet::new();
    if let Some(twice) = photos.iter().find(|p| !seen.insert(p.id)) {
        return Err(GroupError::DuplicatePhoto(twice.id));
    }
    photos.chunks(GROUP_MAX).map(pack_group).collect()
}

/// The records of a group, in the order of its ids. See the module docs for what is checked first.
pub fn unpack_group(group: &BeforeGroup) -> Result<Vec<Photo>, GroupError> {
    check_ids(&group.photos)?;
    unpack_capped(group, unpacked_cap(group.photos.len()))
}

fn unpack_capped(group: &BeforeGroup, cap: usize) -> Result<Vec<Photo>, GroupError> {
    let json = decompress_to_vec_zlib_with_limit(&group.packed.0, cap).map_err(|e| match e.status {
        TINFLStatus::HasMoreOutput => GroupError::TooLarge,
        _ => GroupError::Inflate,
    })?;
    let records: Vec<Photo> = serde_json::from_slice(&json).map_err(|_| GroupError::NotRecords)?;
    if records.len() != group.photos.len() || !records.iter().zip(&group.photos).all(|(r, id)| r.id == *id) {
        return Err(GroupError::IdsDiffer);
    }
    Ok(records)
}

/// Takes the record of `id` out of `group`: the record, and what is left of the group packed again (`None` when the photo
/// was the only one). A group can hold fewer than [`GROUP_MAX`] after this, which is why a photo's place in a chunk is
/// found by adding up the lengths of its groups (`BeforeChunk::locate`).
pub fn take_photo(group: &BeforeGroup, id: PhotoId) -> Result<(Photo, Option<BeforeGroup>), GroupError> {
    let mut records = unpack_group(group)?;
    let at = records.iter().position(|r| r.id == id).ok_or(GroupError::NotInGroup(id))?;
    let taken = records.remove(at);
    if records.is_empty() {
        return Ok((taken, None));
    }
    let rest: Vec<&Photo> = records.iter().collect();
    Ok((taken, Some(pack_group(&rest)?)))
}

/// `group` with the record of `photo.id` replaced by `photo`, packed again, in the same place. The photo must be in it.
pub fn replace_photo(group: &BeforeGroup, photo: &Photo) -> Result<BeforeGroup, GroupError> {
    let mut records = unpack_group(group)?;
    let slot = records.iter_mut().find(|r| r.id == photo.id).ok_or(GroupError::NotInGroup(photo.id))?;
    *slot = photo.clone();
    let all: Vec<&Photo> = records.iter().collect();
    pack_group(&all)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lcc_catalog::imports::BeforeChunk;
    use lcc_catalog::{HistoryStep, Source};
    use lcc_develop::DevelopSettings;

    use super::*;

    /// A record with some history and keywords, different for each `i`.
    pub(crate) fn record(i: u64) -> Photo {
        let mut p =
            Photo::new(PhotoId(i), Source::File { path: format!("/pics/{i}.cr3") }, &format!("{i}.cr3"), "CR3", 6000, 4000, "2026-01-01T00:00:00");
        p.rating = (i % 6) as u8;
        p.meta.keywords = vec![format!("kw{}", i % 7), "common".into()];
        p.meta.gps = Some((i as f64 / 10.0, -(i as f64) / 7.0));
        let mut d = DevelopSettings::default();
        d.light.exposure = i as f64 / 100.0;
        p.develop = Arc::new(d.clone());
        p.history = (0..3).map(|k| HistoryStep { label: format!("step {k}"), settings: Arc::new(d.clone()), batch: None }).collect();
        p.edited = Some("2026-01-02T00:00:00".into());
        p
    }

    fn many(n: u64) -> Vec<Photo> {
        (1..=n).map(record).collect()
    }

    fn refs(v: &[Photo]) -> Vec<&Photo> {
        v.iter().collect()
    }

    #[test]
    fn a_group_of_1_49_50_records_round_trips_and_51_do_not_fit_one() {
        for n in [1u64, 2, 49, 50] {
            let photos = many(n);
            let group = pack_group(&refs(&photos)).unwrap();
            assert_eq!(group.photos, photos.iter().map(|p| p.id).collect::<Vec<_>>(), "the ids stand outside, in order");
            assert_eq!(unpack_group(&group).unwrap(), photos, "{n} records");
        }
        let photos = many(51);
        assert_eq!(pack_group(&refs(&photos)), Err(GroupError::TooManyPhotos));
    }

    #[test]
    fn a_chunk_is_built_into_groups_of_fifty_and_what_is_left() {
        let photos = many(51);
        let groups = pack_groups(&refs(&photos)).unwrap();
        assert_eq!(groups.iter().map(|g| g.photos.len()).collect::<Vec<_>>(), [50, 1]);
        let chunk = BeforeChunk { groups, albums: vec![] };
        assert!(chunk.is_well_formed());
        assert_eq!(chunk.photo_count(), 51);
        let all: Vec<Photo> = chunk.groups.iter().flat_map(|g| unpack_group(g).unwrap()).collect();
        assert_eq!(all, photos);
        for n in [100u64, 2500, 101] {
            let photos = many(n);
            let sizes: Vec<usize> = pack_groups(&refs(&photos)).unwrap().iter().map(|g| g.photos.len()).collect();
            assert_eq!(sizes.iter().sum::<usize>(), n as usize);
            assert!(sizes.iter().all(|s| (1..=GROUP_MAX).contains(s)));
            assert_eq!(sizes.len(), (n as usize).div_ceil(GROUP_MAX));
        }
    }

    #[test]
    fn an_empty_list_has_no_groups_and_an_empty_group_is_refused() {
        assert_eq!(pack_groups(&[]), Ok(vec![]));
        assert_eq!(pack_group(&[]), Err(GroupError::Empty));
        let empty = BeforeGroup { photos: vec![], packed: Packed(compress_to_vec_zlib(b"[]", 6)) };
        assert_eq!(unpack_group(&empty), Err(GroupError::Empty));
    }

    #[test]
    fn a_photo_twice_is_refused_when_packing_and_when_unpacking() {
        let photos = many(3);
        let mut list = refs(&photos);
        list.push(&photos[1]);
        assert_eq!(pack_group(&list), Err(GroupError::DuplicatePhoto(PhotoId(2))));
        assert_eq!(pack_groups(&list), Err(GroupError::DuplicatePhoto(PhotoId(2))));
        // twice across two groups of one list
        let many = many(60);
        let mut list = refs(&many);
        list.push(&many[0]);
        assert_eq!(pack_groups(&list), Err(GroupError::DuplicatePhoto(PhotoId(1))));
        // a stored group whose ids repeat, with records that do repeat
        let json = serde_json::to_vec(&[&photos[0], &photos[0]]).unwrap();
        let stored = BeforeGroup { photos: vec![PhotoId(1), PhotoId(1)], packed: Packed(compress_to_vec_zlib(&json, 6)) };
        assert_eq!(unpack_group(&stored), Err(GroupError::DuplicatePhoto(PhotoId(1))));
    }

    #[test]
    fn a_photo_leaves_its_group_and_the_group_is_packed_again() {
        let photos = many(50);
        let group = pack_group(&refs(&photos)).unwrap();
        // from the middle, from the first place, from the last
        for (id, at) in [(25u64, 24usize), (1, 0), (50, 49)] {
            let (taken, rest) = take_photo(&group, PhotoId(id)).unwrap();
            assert_eq!(taken, photos[at]);
            let rest = rest.unwrap();
            let mut expected = photos.clone();
            expected.remove(at);
            assert_eq!(rest.photos.len(), 49);
            assert_eq!(unpack_group(&rest).unwrap(), expected);
            assert_eq!(rest.photos, expected.iter().map(|p| p.id).collect::<Vec<_>>());
        }
        // the only photo: nothing left
        let one = pack_group(&[&photos[0]]).unwrap();
        assert_eq!(take_photo(&one, PhotoId(1)).map(|(p, rest)| (p.id, rest)), Ok((PhotoId(1), None)));
        // a photo that is not in it
        assert_eq!(take_photo(&group, PhotoId(99)).map(|_| ()), Err(GroupError::NotInGroup(PhotoId(99))));
    }

    #[test]
    fn a_photo_that_left_its_group_leaves_the_chunk_findable_by_index() {
        // 3 groups of 50, 50 and 7; the photo with id 60 (the 10th of the second group) is dropped
        let photos = many(107);
        let mut chunk = BeforeChunk { groups: pack_groups(&refs(&photos)).unwrap(), albums: vec![] };
        let (_, rest) = take_photo(&chunk.groups[1], PhotoId(60)).unwrap();
        chunk.groups[1] = rest.unwrap();
        assert!(chunk.is_well_formed());
        assert_eq!(chunk.photo_count(), 106);
        // the index counts photos through the chunk: it is found by adding up the lengths, never by dividing by 50
        let found: Vec<PhotoId> = (0..106).map(|i| chunk.photo_at(i).unwrap()).collect();
        let expected: Vec<PhotoId> = photos.iter().map(|p| p.id).filter(|id| id.0 != 60).collect();
        assert_eq!(found, expected);
        // and unpacking the group a photo is located in gives that photo at that place
        let (g, at) = chunk.locate(99).unwrap();
        assert_eq!((g, at), (2, 0), "the groups hold 50, 49 and 7");
        assert_eq!(unpack_group(&chunk.groups[g]).unwrap()[at].id, PhotoId(101));
        let (g, at) = chunk.locate(58).unwrap();
        assert_eq!((g, at), (1, 8));
        assert_eq!(unpack_group(&chunk.groups[g]).unwrap()[at].id, PhotoId(59));
        let (g, at) = chunk.locate(59).unwrap();
        assert_eq!(unpack_group(&chunk.groups[g]).unwrap()[at].id, PhotoId(61), "the photo after the one that left");
        assert_eq!(chunk.locate(106), None);
    }

    #[test]
    fn a_record_of_a_group_is_replaced_in_its_place() {
        let photos = many(10);
        let group = pack_group(&refs(&photos)).unwrap();
        let mut changed = photos[4].clone();
        changed.rating = 5;
        changed.meta.title = "New".into();
        let again = replace_photo(&group, &changed).unwrap();
        assert_eq!(again.photos, group.photos);
        let mut expected = photos.clone();
        expected[4] = changed.clone();
        assert_eq!(unpack_group(&again).unwrap(), expected);
        assert_eq!(replace_photo(&group, &record(99)), Err(GroupError::NotInGroup(PhotoId(99))));
    }

    // ---- hostile bytes

    fn stored(ids: &[u64], json: &[u8]) -> BeforeGroup {
        BeforeGroup { photos: ids.iter().map(|i| PhotoId(*i)).collect(), packed: Packed(compress_to_vec_zlib(json, 6)) }
    }

    #[test]
    fn truncated_empty_and_damaged_bytes_are_an_error_and_never_a_panic() {
        let photos = many(20);
        let good = pack_group(&refs(&photos)).unwrap();
        for cut in [0, 1, 2, 5, good.packed.0.len() / 2, good.packed.0.len() - 1] {
            let g = BeforeGroup { photos: good.photos.clone(), packed: Packed(good.packed.0[..cut].to_vec()) };
            assert_eq!(unpack_group(&g), Err(GroupError::Inflate), "cut at {cut}");
        }
        // a byte flipped in the middle (the stream or its check)
        for at in [good.packed.0.len() / 3, good.packed.0.len() - 2, good.packed.0.len() - 1] {
            let mut bytes = good.packed.0.clone();
            if let Some(b) = bytes.get_mut(at) {
                *b ^= 0x5a;
            }
            let g = BeforeGroup { photos: good.photos.clone(), packed: Packed(bytes) };
            assert!(unpack_group(&g).is_err(), "a byte flipped at {at}");
        }
        // not zlib at all
        let g = BeforeGroup { photos: good.photos.clone(), packed: Packed(b"this is not compressed".to_vec()) };
        assert_eq!(unpack_group(&g), Err(GroupError::Inflate));
    }

    #[test]
    fn a_group_that_does_not_hold_exactly_its_ids_in_order_is_an_error() {
        let photos = many(5);
        let good = pack_group(&refs(&photos)).unwrap();
        let ids = |v: &[u64]| v.iter().map(|i| PhotoId(*i)).collect::<Vec<_>>();
        // other ids, swapped ids, fewer, more, a repeat of an id of the records, a missing one
        for wrong in
            [ids(&[1, 2, 3, 4, 6]), ids(&[2, 1, 3, 4, 5]), ids(&[1, 2, 3, 4]), ids(&[1, 2, 3, 4, 5, 6]), ids(&[5, 4, 3, 2, 1]), ids(&[1, 2, 3, 4, 4])]
        {
            let g = BeforeGroup { photos: wrong.clone(), packed: good.packed.clone() };
            assert!(unpack_group(&g).is_err(), "ids {wrong:?}");
        }
        assert_eq!(unpack_group(&BeforeGroup { photos: ids(&[2, 1, 3, 4, 5]), packed: good.packed.clone() }), Err(GroupError::IdsDiffer));
        assert_eq!(unpack_group(&BeforeGroup { photos: ids(&[1, 2, 3, 4, 6]), packed: good.packed.clone() }), Err(GroupError::IdsDiffer));
        // more ids than a group may hold
        let g = BeforeGroup { photos: (1..=51).map(PhotoId).collect(), packed: good.packed.clone() };
        assert_eq!(unpack_group(&g), Err(GroupError::TooManyPhotos));
    }

    #[test]
    fn valid_zlib_with_nonsense_inside_is_not_records() {
        let one = serde_json::to_vec(&record(1)).unwrap();
        for (what, json) in [
            ("text", b"not json at all".to_vec()),
            ("empty", Vec::new()),
            ("numbers", b"[1, 2]".to_vec()),
            ("an object", b"{\"id\": 1}".to_vec()),
            ("a record, not a list", one.clone()),
            ("a list of objects that are not records", b"[{\"id\": 1}]".to_vec()),
            ("null", b"null".to_vec()),
            ("nested deeper than the parser reads", [vec![b'['; 400], vec![b']'; 400]].concat()),
            ("a record with the id of a string", br#"[{"id":"x"}]"#.to_vec()),
        ] {
            let g = stored(&[1], &json);
            assert!(matches!(unpack_group(&g), Err(GroupError::NotRecords | GroupError::IdsDiffer)), "{what}");
        }
        // a list that is cut off inside a record
        let cut = [b"[".as_slice(), &one[..one.len() / 2]].concat();
        assert_eq!(unpack_group(&stored(&[1], &cut)), Err(GroupError::NotRecords));
        // a list of the right length with the wrong id
        let wrong = serde_json::to_vec(&[record(2)]).unwrap();
        assert_eq!(unpack_group(&stored(&[1], &wrong)), Err(GroupError::IdsDiffer));
    }

    #[test]
    fn a_zip_bomb_stops_at_the_cap_and_the_cap_does_not_come_from_the_stored_data() {
        // the cap is two constants and the number of ids, which is checked first
        assert_eq!(unpacked_cap(1), UNPACKED_PER_PHOTO_MAX);
        assert_eq!(unpacked_cap(0), 0);
        assert_eq!(unpacked_cap(GROUP_MAX), UNPACKED_GROUP_MAX);
        assert_eq!(unpacked_cap(usize::MAX), UNPACKED_GROUP_MAX, "no overflow");
        assert!(unpacked_cap(7) <= UNPACKED_GROUP_MAX);
        // a one-photo group whose bytes unpack to just over its cap: refused as too large, not as damaged
        let bomb = vec![b' '; UNPACKED_PER_PHOTO_MAX + 1];
        let g = stored(&[1], &bomb);
        assert!(g.packed.0.len() < 1 << 20, "it is small packed: {}", g.packed.0.len());
        assert_eq!(unpack_group(&g), Err(GroupError::TooLarge));
        // just under it is read (an empty list: not the group's one photo)
        let under = [b"[".as_slice(), &vec![b' '; UNPACKED_PER_PHOTO_MAX - 3], b"]"].concat();
        assert_eq!(unpack_group(&stored(&[1], &under)), Err(GroupError::IdsDiffer));
        // exactly at the cap (read: and not records)
        let at = vec![b' '; UNPACKED_PER_PHOTO_MAX];
        assert_eq!(unpack_group(&stored(&[1], &at)), Err(GroupError::NotRecords));
        // the same bytes in a group of two ids have twice the room
        assert_eq!(unpack_group(&stored(&[1, 2], &bomb)), Err(GroupError::NotRecords));
        // the injected cap is the one used
        assert_eq!(unpack_capped(&stored(&[1], &[b' '; 100]), 99), Err(GroupError::TooLarge));
        assert_eq!(unpack_capped(&stored(&[1], &[b' '; 100]), 100), Err(GroupError::NotRecords));
    }

    #[test]
    fn a_record_too_large_to_unpack_is_refused_when_it_is_packed() {
        let mut p = record(1);
        p.meta.caption = "x".repeat(UNPACKED_PER_PHOTO_MAX + 1);
        assert_eq!(pack_group(&[&p]), Err(GroupError::TooLarge));
        // two of them fit a group of two
        let mut p = record(1);
        p.meta.caption = "x".repeat(UNPACKED_PER_PHOTO_MAX - (1 << 16));
        let mut q = record(2);
        q.meta.caption = "y".repeat(UNPACKED_PER_PHOTO_MAX - (1 << 16));
        let g = pack_group(&[&p, &q]).unwrap();
        assert_eq!(unpack_group(&g).unwrap(), vec![p, q]);
    }

    #[test]
    fn a_settings_reference_in_stored_bytes_is_not_records() {
        // a checkpoint writes settings by reference; a group is never made that way, and one that is cannot be read back
        let mut v = serde_json::to_value([record(1)]).unwrap();
        if let Some(h) = v.pointer_mut("/0/history/0/settings") {
            *h = serde_json::json!("00000000000000000000000000000001");
        }
        assert_eq!(unpack_group(&stored(&[1], &serde_json::to_vec(&v).unwrap())), Err(GroupError::NotRecords));
    }

    /// A small deterministic generator for the fuzz-style tests below (no dependency for it).
    fn next(state: &mut u64) -> u64 {
        *state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *state >> 33
    }

    #[test]
    fn random_bytes_and_random_ids_are_never_a_panic() {
        let mut state = 7u64;
        for _ in 0..300 {
            let bytes: Vec<u8> = (0..next(&mut state) % 400).map(|_| next(&mut state) as u8).collect();
            let ids: Vec<PhotoId> = (0..next(&mut state) % 60).map(|_| PhotoId(next(&mut state) % 70)).collect();
            assert!(unpack_group(&BeforeGroup { photos: ids.clone(), packed: Packed(bytes.clone()) }).is_err());
            // and the same bytes as the inside of a valid stream
            assert!(unpack_group(&stored(&[next(&mut state) % 4], &bytes)).is_err());
        }
    }

    #[test]
    fn a_good_group_with_every_byte_damaged_in_turn_is_never_a_panic() {
        let photos = many(3);
        let good = pack_group(&refs(&photos)).unwrap();
        for at in 0..good.packed.0.len() {
            let mut bytes = good.packed.0.clone();
            if let Some(b) = bytes.get_mut(at) {
                *b = !*b;
            }
            if let Ok(records) = unpack_group(&BeforeGroup { photos: good.photos.clone(), packed: Packed(bytes) }) {
                assert_eq!(records, photos, "a damaged byte that still unpacks must unpack to the same records (byte {at})");
            }
        }
    }
}
