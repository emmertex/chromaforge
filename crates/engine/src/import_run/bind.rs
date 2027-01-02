//! Bind: the units made from the live catalog, as the ops and the rows of one chunk.
//!
//! Bind runs inside the turn ([`crate::Session::chunk_turn`] hands it the live catalog) and cannot change the records. It
//! checks each unit against what is live now, and makes
//!
//! - **the ops**, unit by unit (kept apart so that the search for a rejected record can apply a prefix of them);
//! - **the rows** of the chunk, with `fp` taken from the record each row stands for;
//! - **the before-images**: the live record of each photo that is replaced *for the first time* by this import, in groups
//!   ([`pack_groups_with`]), the members appended to albums that were there, and
//!   the labels that were where it sets one;
//! - **the exceptions**: every unit's lines, and its counts folded into counters under the caps of the journal.
//!
//! A unit is **stale** when the record it was planned from is not the live one any more (`Arc::ptr_eq`): it is not applied as
//! planned, and the units are asked for again.
//!
//! **Before-image groups.** They are packed before the turn, from the records the plan was made from ([`prepack`]), which at
//! bind are the live ones (a unit whose record was not is stale). Bind then takes the photos that still need one (a unit
//! can have been dropped by a stop at a rejected record, or the photo can have a before-image already) and keeps every group
//! that is still whole; a group that lost a photo is packed again from the live records of those left ([`groups_now`]). A
//! group is never found by dividing by 50: a group holds between 1 and [`GROUP_MAX`] photos and closes early when its
//! records are large.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use lcc_catalog::imports::{
    BeforeChunk, BeforeGroup, COUNTER_EXAMPLE_BYTES_MAX, COUNTER_EXAMPLES_MAX, COUNTER_KEYS_MAX, ChunkRows, ExceptionChunk, ExceptionCounter,
    ExceptionKind, GROUP_MAX, ImportRecord, LabelMark, PhotoRow,
};
use lcc_catalog::record::{fp, fp_when_added};
use lcc_catalog::{AlbumId, Catalog, ColorLabel, Op, Photo, PhotoId};

use super::plan::{Ticker, changed_since, newest_fps};
use super::unit::{Record, Unit};
use crate::before_group::{GroupError, PackLimits, pack_group_with, pack_groups_with};
use crate::lightroom_labels::wanted as wanted_label;

/// Why the units could not be bound as they are.
#[derive(Debug, PartialEq)]
pub(super) enum Unfit {
    /// A record the plan was made from is not the live one any more: ask for the units again.
    Stale,
    /// Something that no user action explains (a record that cannot be hashed or packed).
    Internal(String),
}

/// What bind left out and counted (kept in the run's [`super::Counts`] once the chunk has landed).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Notes {
    /// Members that were no longer in the library and were left out of an album.
    pub members_gone: u64,
    /// Albums that were gone when their members were to be appended.
    pub albums_gone: u64,
}

/// The ops of each unit, in order, and what binding noted.
#[derive(Debug)]
pub(super) struct Ops {
    pub per_unit: Vec<Vec<Op>>,
    /// The members each `Append` unit actually appended, by unit (index into the units), for the before-images.
    pub appended: Vec<(usize, AlbumId, Vec<PhotoId>)>,
    /// The labels set, with what was there.
    pub labels: Vec<LabelMark>,
    pub notes: Notes,
}

/// Whether an import may give the library names of colour labels: it has no photo yet (recently deleted ones and those of a
/// folder that was only browsed count) and no such name of its own.
pub(crate) fn takes_label_names(cat: &Catalog) -> bool {
    cat.photos().next().is_none() && ColorLabel::ALL.into_iter().all(|l| cat.custom_label_name(l).is_none())
}

/// The names of colour labels that the import `rec` has set.
pub(crate) fn label_names_set(rec: &ImportRecord) -> Vec<(ColorLabel, String)> {
    let marks = rec.before.values().flat_map(|b| &b.labels);
    marks
        .filter_map(|m| match m {
            LabelMark::Name { label, set, .. } => Some((*label, set.clone().unwrap_or_else(|| format!("{label:?}")))),
            LabelMark::Folder { .. } | LabelMark::Album { .. } => None,
        })
        .collect()
}

/// The ops that give the library these `names` of its five colour labels; each that changes one is noted in `ops`.
pub(super) fn name_labels(cat: &Catalog, names: &[Option<String>; 5], ops: &mut Ops) -> Vec<Op> {
    let mut out = Vec::new();
    for (label, set) in ColorLabel::ALL.into_iter().zip(names) {
        let before = cat.custom_label_name(label).map(str::to_string);
        if before != *set {
            ops.labels.push(LabelMark::Name { label, before, set: set.clone() });
            out.push(Op::SetLabelName { label, name: set.clone() });
        }
    }
    out
}

/// The ops of `units` against the live catalog `cat`.
pub(super) fn unit_ops(cat: &Catalog, units: &[Unit]) -> Result<Ops, Unfit> {
    // the member lists as they stand after the earlier units of this chunk: an album made earlier in it, or appended twice
    let mut lists: BTreeMap<AlbumId, Vec<PhotoId>> = BTreeMap::new();
    let mut out = Ops { per_unit: Vec::with_capacity(units.len()), appended: Vec::new(), labels: Vec::new(), notes: Notes::default() };
    for (n, unit) in units.iter().enumerate() {
        let ops = match &unit.record {
            Record::AddPhoto { photo, label_names, .. } => {
                let mut ops = Vec::new();
                if !label_names.is_empty() && takes_label_names(cat) {
                    for (label, name) in label_names {
                        out.labels.push(LabelMark::Name { label: *label, before: None, set: Some(name.clone()) });
                        ops.push(Op::SetLabelName { label: *label, name: Some(name.clone()) });
                    }
                }
                ops.push(Op::AddPhoto { photo: photo.clone() });
                ops
            }
            Record::ReplacePhoto { merged, live, .. } => {
                if !cat.photo(live.id).is_some_and(|now| Arc::ptr_eq(now, live)) {
                    return Err(Unfit::Stale);
                }
                vec![cat.replace_photo_ops((**merged).clone()).map_err(|e| Unfit::Internal(e.to_string()))?]
            }
            Record::BoundPhoto { .. } | Record::SkippedPhoto { .. } => Vec::new(),
            Record::Album { ops, .. } => {
                for op in ops {
                    note_album_ops(op, &mut lists, 0);
                }
                ops.clone()
            }
            Record::Stack { ops, .. } => ops.clone(),
            Record::Append { album, members, keep_before } => {
                let base = match lists.get(album) {
                    Some(l) => Some(l.clone()),
                    None => cat.album(*album).map(|a| a.photos.clone()),
                };
                let Some(base) = base else {
                    out.notes.albums_gone = out.notes.albums_gone.saturating_add(1);
                    out.per_unit.push(Vec::new());
                    continue;
                };
                let have: HashSet<PhotoId> = base.iter().copied().collect();
                let mut seen = HashSet::new();
                let mut appended = Vec::new();
                for m in members {
                    if !cat.photo(*m).is_some() {
                        out.notes.members_gone = out.notes.members_gone.saturating_add(1);
                    } else if !have.contains(m) && seen.insert(*m) {
                        appended.push(*m);
                    }
                }
                if appended.is_empty() {
                    out.per_unit.push(Vec::new());
                    continue;
                }
                let mut list = base;
                list.extend(appended.iter().copied());
                lists.insert(*album, list.clone());
                if *keep_before {
                    out.appended.push((n, *album, appended));
                }
                vec![Op::SetAlbumPhotos { id: *album, photos: list }]
            }
            Record::FolderLabel { folder, label, replace } => {
                let before = cat.folder_color_label(folder);
                if wanted_label(before, *label, *replace) {
                    out.labels.push(LabelMark::Folder { folder: folder.clone(), before, set: *label });
                    vec![cat.folder_label_op(folder, Some(*label))]
                } else {
                    Vec::new()
                }
            }
            Record::AlbumLabel { album, label, replace } => match cat.album(*album) {
                Some(a) if wanted_label(a.label, *label, *replace) => {
                    out.labels.push(LabelMark::Album { album: *album, before: a.label, set: *label });
                    vec![Op::SetAlbumLabel { id: *album, label: Some(*label) }]
                }
                _ => Vec::new(),
            },
        };
        out.per_unit.push(ops);
    }
    Ok(out)
}

/// What the ops of a unit say of the members of the albums they make or set (batches nested at most 16 deep).
fn note_album_ops(op: &Op, lists: &mut BTreeMap<AlbumId, Vec<PhotoId>>, depth: usize) {
    match op {
        Op::AddAlbum { album } => {
            lists.insert(album.id, album.photos.clone());
        }
        Op::SetAlbumPhotos { id, photos } => {
            lists.insert(*id, photos.clone());
        }
        Op::Batch { ops } if depth < 16 => ops.iter().for_each(|o| note_album_ops(o, lists, depth + 1)),
        _ => {}
    }
}

/// After a batch was applied and taken back (the catalog refused the chunk, or a try of the search was undone), the live records
/// are the same as they were but are new `Arc`s, so `Arc::ptr_eq` says "changed" for every photo the batch replaced. The records
/// a unit was planned from are compared by value instead, once, and the unit is pointed at the live `Arc` again. `false`: one is
/// really different (the user changed it, or it is gone): the units are stale.
pub(super) fn repin(units: &mut [Unit], cat: &Catalog) -> bool {
    units.iter_mut().all(|u| match &mut u.record {
        Record::ReplacePhoto { live, .. } => match cat.photo(live.id) {
            Some(now) if Arc::ptr_eq(now, live) => true,
            Some(now) if **now == **live => {
                *live = now.clone();
                true
            }
            _ => false,
        },
        _ => true,
    })
}

// ---- rows

/// The photos of `units` that this import (`rec`) has replaced before and that have changed since: their `fp` is not the one of
/// the import's newest row of them. With each, that `fp`. An update replaces them all the same (that is what the import was told to
/// do), but their new row keeps the older `fp`: the photo goes on counting as changed, so that taking the import back leaves it as
/// it is instead of putting back the record from before both updates, without what the user did in between.
pub(super) fn changed_between(cat: &Catalog, rec: Option<&ImportRecord>, units: &[Unit], has_before: &HashSet<PhotoId>) -> HashMap<PhotoId, u64> {
    let again = |u: &Unit| match &u.record {
        Record::ReplacePhoto { live, .. } if has_before.contains(&live.id) => Some(live.id),
        _ => None,
    };
    let again: HashSet<PhotoId> = units.iter().filter_map(again).collect();
    // (hardly ever one: two images of the source that are one file)
    if again.is_empty() {
        return HashMap::new();
    }
    let mut newest = rec.and_then(|rec| newest_fps(rec, Some(&again), &mut Ticker::new(None))).unwrap_or_default();
    newest.retain(|id, fp| cat.photo(*id).is_some_and(|live| changed_since(live, Some(*fp))));
    newest
}

/// The rows of the chunk, in the order of the units. `changed`: [`changed_between`].
pub(super) fn rows_of(units: &[Unit], changed: &HashMap<PhotoId, u64>) -> Result<ChunkRows, Unfit> {
    let mut rows = ChunkRows::default();
    for u in units {
        match &u.record {
            Record::AddPhoto { identity, photo, .. } => {
                let fp = fp_when_added(photo).map_err(|e| Unfit::Internal(e.to_string()))?;
                rows.photos.push(PhotoRow {
                    identity: identity.clone(),
                    source_id: u.source_id,
                    photo: Some(photo.id),
                    added: true,
                    skipped: false,
                    fp: Some(fp),
                });
            }
            Record::ReplacePhoto { identity, merged, .. } => {
                let fp = fp(merged).map_err(|e| Unfit::Internal(e.to_string()))?;
                rows.photos.push(PhotoRow {
                    identity: identity.clone(),
                    source_id: u.source_id,
                    photo: Some(merged.id),
                    added: false,
                    skipped: false,
                    fp: Some(changed.get(&merged.id).copied().unwrap_or(fp)),
                });
            }
            Record::BoundPhoto { identity, photo } => {
                rows.photos.push(PhotoRow {
                    identity: identity.clone(),
                    source_id: u.source_id,
                    photo: Some(*photo),
                    added: false,
                    skipped: false,
                    fp: None,
                });
            }
            Record::SkippedPhoto { identity, photo } => {
                rows.photos.push(PhotoRow {
                    identity: identity.clone(),
                    source_id: u.source_id,
                    photo: *photo,
                    added: false,
                    skipped: true,
                    fp: None,
                });
            }
            Record::Album { row, .. } => rows.albums.extend(row.iter().cloned()),
            Record::Stack { row, .. } => rows.stacks.extend(row.iter().cloned()),
            Record::Append { .. } | Record::FolderLabel { .. } | Record::AlbumLabel { .. } => {}
        }
    }
    Ok(rows)
}

// ---- before-images

/// The photos of `units` that need a before-image now, in the order of the units: replaced by a unit, not touched by this
/// import before (`has_before`), once only.
pub(super) fn wanted(units: &[Unit], has_before: &HashSet<PhotoId>) -> Vec<Arc<Photo>> {
    let mut seen = HashSet::new();
    units
        .iter()
        .filter_map(|u| match &u.record {
            Record::ReplacePhoto { live, .. } if !has_before.contains(&live.id) && seen.insert(live.id) => Some(live.clone()),
            _ => None,
        })
        .collect()
}

/// A group packed on the plan's records, with the photos it holds.
#[derive(Clone, Debug)]
pub(super) struct Prepacked {
    pub groups: Vec<BeforeGroup>,
}

/// Why a chunk's before-images could not be packed.
#[derive(Debug, PartialEq)]
pub(super) enum PackFault {
    /// These photos' records are too large to pack (they weigh more than a group may unpack to): they cannot be put back by
    /// a start over, so the units that replace them are left out.
    TooLarge(Vec<PhotoId>),
    Internal(String),
}

/// The chunk's groups, packed from the records of `wanted`.
pub(super) fn prepack(wanted: &[Arc<Photo>], limits: PackLimits) -> Result<Prepacked, PackFault> {
    let refs: Vec<&Photo> = wanted.iter().map(|p| &**p).collect();
    match pack_groups_with(&refs, limits) {
        Ok(groups) => Ok(Prepacked { groups }),
        Err(GroupError::TooLarge) => {
            // (only a record that is too large by itself can be: a group closes before the record that takes it past its size)
            let too_large: Vec<PhotoId> =
                refs.iter().filter(|p| matches!(pack_group_with(&[**p], limits), Err(GroupError::TooLarge))).map(|p| p.id).collect();
            if too_large.is_empty() {
                Err(PackFault::Internal("a chunk's before-images are too large and no one record is".into()))
            } else {
                Err(PackFault::TooLarge(too_large))
            }
        }
        Err(e) => Err(PackFault::Internal(e.to_string())),
    }
}

/// The before-images of the chunk as it stands now: every prepacked group that still holds exactly the photos that need one
/// is kept as it is; a group that has lost one is packed again from the live records of the photos left, and a group that
/// has lost all is dropped.
pub(super) fn groups_now(prepacked: &Prepacked, wanted: &[Arc<Photo>], limits: PackLimits) -> Result<Vec<BeforeGroup>, Unfit> {
    let live: BTreeMap<PhotoId, &Arc<Photo>> = wanted.iter().map(|p| (p.id, p)).collect();
    let mut covered = BTreeSet::new();
    let mut out = Vec::new();
    for group in &prepacked.groups {
        let left: Vec<&Arc<Photo>> = group.photos.iter().filter_map(|id| live.get(id).copied()).collect();
        covered.extend(group.photos.iter().copied());
        if left.len() == group.photos.len() {
            out.push(group.clone());
        } else if !left.is_empty() {
            let refs: Vec<&Photo> = left.iter().map(|p| &***p).collect();
            out.push(pack_group_with(&refs, limits).map_err(|e| Unfit::Internal(e.to_string()))?);
        }
    }
    // (a photo that needs one and that no group holds: packed behind the others)
    let rest: Vec<&Photo> = wanted.iter().filter(|p| !covered.contains(&p.id)).map(|p| &**p).collect();
    if !rest.is_empty() {
        out.extend(pack_groups_with(&rest, limits).map_err(|e| Unfit::Internal(e.to_string()))?);
    }
    debug_assert!(out.iter().all(|g| (1..=GROUP_MAX).contains(&g.photos.len())));
    Ok(out)
}

/// The chunk's before-images: the groups, and the members appended to albums that were there.
pub(super) fn before_of(groups: Vec<BeforeGroup>, ops: &Ops) -> BeforeChunk {
    let mut albums: Vec<(AlbumId, Vec<PhotoId>)> = Vec::new();
    for (_, album, appended) in &ops.appended {
        match albums.iter_mut().find(|(a, _)| a == album) {
            Some((_, list)) => list.extend(appended.iter().copied()),
            None => albums.push((*album, appended.clone())),
        }
    }
    BeforeChunk { groups, albums, labels: ops.labels.clone() }
}

// ---- exceptions

/// The lines of the units, and their counts under the caps of [`ExceptionChunk`]: [`COUNTER_KEYS_MAX`] keys (what would have
/// been counted under another is added to `overflow`, so nothing is lost without being said), [`COUNTER_EXAMPLES_MAX`] examples
/// of a key, each cut at [`COUNTER_EXAMPLE_BYTES_MAX`] bytes at a character boundary.
pub(super) fn exceptions_of(units: &[Unit]) -> ExceptionChunk {
    let mut out = ExceptionChunk::default();
    let mut at: BTreeMap<(ExceptionKind, &str), usize> = BTreeMap::new();
    for u in units {
        out.lines.extend(u.lines.iter().cloned());
        for c in &u.counts {
            let n = match at.get(&(c.kind, c.field.as_str())) {
                Some(n) => *n,
                None if out.counters.len() >= COUNTER_KEYS_MAX => {
                    out.overflow = out.overflow.saturating_add(1);
                    continue;
                }
                None => {
                    out.counters.push(ExceptionCounter { kind: c.kind, field: c.field.clone(), count: 0, examples: Vec::new() });
                    let n = out.counters.len().saturating_sub(1);
                    at.insert((c.kind, c.field.as_str()), n);
                    n
                }
            };
            if let Some(counter) = out.counters.get_mut(n) {
                counter.count = counter.count.saturating_add(1);
                if let Some(e) = &c.example
                    && counter.examples.len() < COUNTER_EXAMPLES_MAX
                {
                    counter.examples.push(cut_at(e, COUNTER_EXAMPLE_BYTES_MAX).to_string());
                }
            }
        }
    }
    out
}

/// `s` cut to at most `max` bytes at a character boundary.
pub(super) fn cut_at(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while !s.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    s.get(..end).unwrap_or_default()
}
