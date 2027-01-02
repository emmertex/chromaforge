//! What a start over works out from the journal's rows and the live catalog, as plain functions: the run
//! ([`super::StartOverRun`]) and the counts that are shown before it ([`super::start_over_counts`]) both call them, so that what
//! the user is told is what the run then does.
//!
//! Nothing here changes a record, and nothing is kept between calls: a list is worked out again from the rows (which no run
//! changes: a start over writes none) and the catalog as it is now, so what the user deleted meanwhile drops out.
//!
//! **Linear.** Each function walks the rows once, and the live albums once (a map of children, and a hash set of the photos that
//! go), never "all albums for each photo".

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use lcc_catalog::imports::{ChunkNo, ImportRecord, LabelMark};
use lcc_catalog::record::fp;
use lcc_catalog::{Album, AlbumId, Catalog, Op, Photo, PhotoId, StackId};

/// How many items a loop goes through between two looks at the cancel flag.
pub(super) const CHECK_EVERY: usize = 2_048;

/// Counts items, and says when the cancel flag is up (looked at every [`CHECK_EVERY`] items, and at the start).
pub(super) struct Ticker<'a> {
    cancel: Option<&'a AtomicBool>,
    n: usize,
    stopped: bool,
}

impl<'a> Ticker<'a> {
    pub fn new(cancel: Option<&'a AtomicBool>) -> Ticker<'a> {
        let stopped = cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        Ticker { cancel, n: 0, stopped }
    }

    /// `true`: stop (the flag was seen up; it stays "stopped").
    pub fn tick(&mut self) -> bool {
        self.n = self.n.wrapping_add(1);
        if !self.stopped && self.n.is_multiple_of(CHECK_EVERY) && self.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            self.stopped = true;
        }
        self.stopped
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// How many items were counted: the work done (for a test that says the work is linear, which a clock cannot).
    #[cfg(test)]
    pub fn ticks(&self) -> usize {
        self.n
    }
}

/// The photos that the import added (a row that is `added` and not `skipped`, and names a photo).
pub(super) fn added_photos(rec: &ImportRecord, t: &mut Ticker<'_>) -> Option<HashSet<PhotoId>> {
    let mut out = HashSet::new();
    for rows in rec.chunks.values() {
        for r in &rows.photos {
            if t.tick() {
                return None;
            }
            if let (true, false, Some(p)) = (r.added, r.skipped, r.photo) {
                out.insert(p);
            }
        }
    }
    Some(out)
}

/// The photos that have a before-image.
pub(super) fn before_ids(rec: &ImportRecord) -> HashSet<PhotoId> {
    rec.before.values().flat_map(|b| b.groups.iter()).flat_map(|g| g.photos.iter().copied()).collect()
}

/// The `fp` of the newest row of this import that has one, for each photo (of `only`, when given): the record as the import's
/// latest touch of the photo left it. Chunks are read in order, and the rows of a chunk in order: the last one wins.
pub(super) fn newest_fps(rec: &ImportRecord, only: Option<&HashSet<PhotoId>>, t: &mut Ticker<'_>) -> Option<HashMap<PhotoId, u64>> {
    let mut out = HashMap::new();
    for rows in rec.chunks.values() {
        for r in &rows.photos {
            if t.tick() {
                return None;
            }
            if let (Some(p), Some(fp)) = (r.photo, r.fp)
                && !r.skipped
                && only.is_none_or(|o| o.contains(&p))
            {
                out.insert(p, fp);
            }
        }
    }
    Some(out)
}

/// Whether the live record has changed since a record that had this `fp`: THE place that says so. One whose `fp` cannot be worked
/// out, or that has none to compare with, counts as changed (the safe direction: a photo is then kept as it is, or the user is
/// told of it).
pub(super) fn changed_since(live: &Photo, had: Option<u64>) -> bool {
    fp(live).ok().is_none_or(|now| had != Some(now))
}

/// [`changed_since`], for a photo that is going to be removed: with it goes the user's own culling badge too, which a restore
/// keeps and `fp` therefore does not hold. (No import sets one.)
pub(super) fn loses_changes(live: &Photo, had: Option<u64>) -> bool {
    changed_since(live, had) || live.cull_report.as_ref().is_some_and(|r| r.manual.is_some())
}

/// Every photo that a row of the import names, added by it or not.
pub(super) fn photos_of_rows(rec: &ImportRecord, t: &mut Ticker<'_>) -> Option<HashSet<PhotoId>> {
    let mut out = HashSet::new();
    for r in rec.chunks.values().flat_map(|rows| &rows.photos) {
        if t.tick() {
            return None;
        }
        out.extend(r.photo);
    }
    Some(out)
}

/// The photos the import appended to albums that were there, by album.
pub(super) fn appended_members(rec: &ImportRecord) -> HashMap<AlbumId, HashSet<PhotoId>> {
    let mut out: HashMap<AlbumId, HashSet<PhotoId>> = HashMap::new();
    for before in rec.before.values() {
        for (album, members) in &before.albums {
            out.entry(*album).or_default().extend(members.iter().copied());
        }
    }
    out
}

// ---- albums and stacks

/// The albums the import added, and which of them go.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct AlbumsPlan {
    /// Added albums that are in the library and go, deepest first: an album comes after every album inside it.
    pub going: Vec<AlbumId>,
    /// Added albums in the library that stay: one of them has a live album inside it that is not going (the user's own, put
    /// there since), and so have the folders above it.
    pub kept: Vec<AlbumId>,
    /// Added albums that are not in the library any more.
    pub gone: u64,
}

/// How deep an album is: the number of folders above it (a loop in a damaged catalog ends at a cap).
fn depth(cat: &Catalog, id: AlbumId) -> usize {
    const CAP: usize = 4_096;
    let mut d = 0usize;
    let mut cur = cat.album(id).and_then(|a| a.parent);
    while let Some(p) = cur {
        d += 1;
        if d >= CAP {
            break;
        }
        cur = cat.album(p).and_then(|a| a.parent);
    }
    d
}

pub(super) fn albums_plan(cat: &Catalog, rec: &ImportRecord, t: &mut Ticker<'_>) -> Option<AlbumsPlan> {
    let mut added: Vec<AlbumId> = Vec::new();
    for rows in rec.chunks.values() {
        for r in &rows.albums {
            if t.tick() {
                return None;
            }
            if let (true, false, Some(a)) = (r.added, r.skipped, r.album) {
                added.push(a);
            }
        }
    }
    added.sort_unstable();
    added.dedup();
    let (mut live, mut gone): (Vec<AlbumId>, u64) = (Vec::new(), 0);
    for a in &added {
        if cat.album(*a).is_some() {
            live.push(*a);
        } else {
            gone = gone.saturating_add(1);
        }
    }
    // the live albums inside each album, in one pass
    let children = cat.album_children_by_parent();
    let mut by_depth: Vec<(usize, AlbumId)> = Vec::with_capacity(live.len());
    for a in &live {
        if t.tick() {
            return None;
        }
        by_depth.push((depth(cat, *a), *a));
    }
    // (deepest first, then by id: an album is looked at after everything inside it)
    by_depth.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let live_set: HashSet<AlbumId> = live.iter().copied().collect();
    let mut going_set: HashSet<AlbumId> = HashSet::new();
    let (mut going, mut kept) = (Vec::new(), Vec::new());
    for (_, a) in by_depth {
        if t.tick() {
            return None;
        }
        // (it goes when everything inside it goes: a live album inside it that is not an added album, or that stays, keeps it)
        let all_inside_go = children.get(&Some(a)).is_none_or(|kids| kids.iter().all(|k| live_set.contains(&k.id) && going_set.contains(&k.id)));
        if all_inside_go {
            going_set.insert(a);
            going.push(a);
        } else {
            kept.push(a);
        }
    }
    kept.sort_unstable();
    Some(AlbumsPlan { going, kept, gone })
}

/// The stacks the import added.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct StacksPlan {
    /// Added stacks that are in the library, by id.
    pub live: Vec<StackId>,
    pub gone: u64,
}

pub(super) fn stacks_plan(cat: &Catalog, rec: &ImportRecord) -> StacksPlan {
    let mut added: Vec<StackId> =
        rec.chunks.values().flat_map(|c| c.stacks.iter()).filter(|r| r.added && !r.skipped).filter_map(|r| r.stack).collect();
    added.sort_unstable();
    added.dedup();
    let (live, gone): (Vec<StackId>, Vec<StackId>) = added.into_iter().partition(|s| cat.stack(*s).is_some());
    StacksPlan { live, gone: gone.len() as u64 }
}

/// The ops that put back the labels and names of labels that are still the ones the import set; one that was changed since
/// stays. What was put back is not in the next plan, so this can be worked out again every turn.
pub(super) fn labels_plan(cat: &Catalog, rec: &ImportRecord) -> Vec<Op> {
    rec.before
        .values()
        .flat_map(|b| &b.labels)
        .filter_map(|m| match m {
            LabelMark::Folder { folder, before, set } => {
                let as_set = *before != Some(*set) && cat.folder_color_label(folder) == Some(*set);
                as_set.then(|| cat.folder_label_op(folder, *before))
            }
            LabelMark::Album { album, before, set } => {
                let as_set = *before != Some(*set) && cat.album(*album).is_some_and(|a| a.label == Some(*set));
                as_set.then_some(Op::SetAlbumLabel { id: *album, label: *before })
            }
            LabelMark::Name { label, before, set } => {
                let as_set = before.as_ref() != Some(set) && cat.custom_label_name(*label) == Some(set.as_str());
                as_set.then(|| Op::SetLabelName { label: *label, name: before.clone() })
            }
        })
        .collect()
}

/// What `album` would hold without the photos that go (`going`) and the members the import appended to it (`appended`): `None`
/// when it holds none of them, and for a folder and a smart album (which hold no photos of their own).
pub(super) fn stripped(album: &Album, going: &HashSet<PhotoId>, appended: &HashMap<AlbumId, HashSet<PhotoId>>) -> Option<Vec<PhotoId>> {
    if album.folder || album.smart.is_some() || album.photos.is_empty() {
        return None;
    }
    let extra = appended.get(&album.id);
    let kept: Vec<PhotoId> = album.photos.iter().copied().filter(|p| !going.contains(p) && !extra.is_some_and(|e| e.contains(p))).collect();
    (kept.len() != album.photos.len()).then_some(kept)
}

// ---- photos

/// The photos to remove from a place in the rows on: row `row` of chunk `chunk` (a chunk that is not there is passed over, a
/// row past the end of its chunk too), in the order of the rows, each once. A row that is `skipped`, or not `added`, is not one.
/// `Some(photo)` is the live photo; `None` is one that is not in the library any more.
pub(super) fn removable_from<'a>(
    rec: &'a ImportRecord,
    cat: &'a Catalog,
    chunk: ChunkNo,
    row: u64,
) -> impl Iterator<Item = (ChunkNo, usize, PhotoId, bool)> + 'a {
    let mut seen: HashSet<PhotoId> = HashSet::new();
    rec.chunks
        .range(chunk..)
        .flat_map(move |(no, rows)| {
            let start = if *no == chunk { usize::try_from(row).unwrap_or(usize::MAX) } else { 0 };
            rows.photos.iter().enumerate().skip(start).map(move |(i, r)| (*no, i, r))
        })
        .filter_map(move |(no, i, r)| {
            let id = r.photo?;
            (r.added && !r.skipped && seen.insert(id)).then(|| (no, i, id, cat.photo(id).is_some()))
        })
}

/// The photos that have a before-image from a place on: the `index`th through chunk `chunk` (counting the photos of the chunk's
/// groups in order), and every chunk after it.
pub(super) fn before_from(rec: &ImportRecord, chunk: ChunkNo, index: u64) -> impl Iterator<Item = PhotoId> + '_ {
    rec.before.range(chunk..).flat_map(move |(no, b)| {
        let skip = if *no == chunk { usize::try_from(index).unwrap_or(usize::MAX) } else { 0 };
        b.groups.iter().flat_map(|g| g.photos.iter().copied()).skip(skip)
    })
}
