//! The counts a Start over is confirmed with: what it would do, from where the import stands, worked out from the catalog and
//! the journal and nothing else.
//!
//! [`start_over_counts`] is a plain function of a [`Catalog`], an [`ImportId`] and a cancel flag. It changes nothing and holds
//! nothing, so a caller can run it on a worker thread with a clone of the catalog and drop the answer if the flag was raised
//! (it then returns `Ok(None)`). It looks at the flag at the start and every [`CHECK_EVERY`](super::plan::CHECK_EVERY) items
//! of every loop, and is linear in the size of the library: the rows once, the live photos once, the live albums once (a hash
//! set of the photos that go is asked for each member), never all albums for each photo.
//!
//! **From where the import stands.** A start over that was interrupted has done part of its work: the counts say what is left.
//! The albums and stacks count only while the phase that removes them is not behind the cursor; the photos to remove count
//! from the cursor of `RemovePhotos` on (none once it is behind), and the photos to restore from the cursor of `RestorePhotos`
//! on. **A photo behind a cursor is never judged again**, so one restored before the interruption is not told as "changed
//! since".
//!
//! **Changed since** means: the live record's `fp` (see `lcc_catalog::record::fp`) is not the `fp` of the newest row of this
//! import that has one ([`super::plan::changed_since`]). It says nothing of who changed it, or why: the wording to the user is
//! "changed since", never "edited by you". A photo whose `fp` cannot be worked out counts as changed (the safe direction: an
//! updated photo is kept as it is). A photo that goes counts as changed for a culling badge too, which is lost with it.
//!
//! **Not counted:** what was changed about a collection that goes (its name, its rules): the journal holds no `fp` of a
//! collection to compare with. The confirmation says so in words.
//!
//! **Gone.** A photo, an album or a stack that is not in the library any more is counted apart in every group (the user
//! deleted it, or an earlier try of the start over removed it); it is never an error and is passed over by the run.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;

use lcc_catalog::imports::{ImportKind, ImportStatus};
use lcc_catalog::{Catalog, PhotoId};

use super::plan::{
    Ticker, added_photos, albums_plan, appended_members, before_from, changed_since, loses_changes, newest_fps, photos_of_rows, removable_from,
    stacks_plan,
};
use lcc_catalog::imports::{ChunkNo, Cursor, ImportId};

pub use crate::import_question::StartOverCounts;

/// Why no counts can be made: the import cannot be started over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountsRefusal {
    NoSuchImport,
    /// It is over (`Complete` or `Forgotten`).
    Ended(ImportStatus),
    /// A stored value of it could not be read: Forget is the way out.
    Damaged,
}

/// What of a start over is still to do, from the header's kind and cursor.
pub(super) struct Left {
    /// Albums and stacks still to remove.
    pub albums: bool,
    /// The albums that lose what the import appended are those after this one (`None`: all have lost it).
    pub strip_after: Option<Option<u64>>,
    /// Where the photos still to remove begin (`None`: none are left).
    pub remove_from: Option<(ChunkNo, u64)>,
    /// Where the photos still to restore begin.
    pub restore_from: (ChunkNo, u64),
}

pub(super) fn left(kind: ImportKind, cursor: Cursor) -> Left {
    let all = Left { albums: true, strip_after: Some(None), remove_from: Some((0, 0)), restore_from: (0, 0) };
    if kind == ImportKind::Import {
        return all;
    }
    match cursor {
        Cursor::StripAlbums { after } => Left { albums: false, strip_after: Some(after), ..all },
        Cursor::RemovePhotos { chunk, row } => Left { albums: false, strip_after: None, remove_from: Some((chunk, row)), restore_from: (0, 0) },
        Cursor::RestorePhotos { chunk, index } => Left { albums: false, strip_after: None, remove_from: None, restore_from: (chunk, index) },
        _ => all,
    }
}

/// The counts for starting over (or finishing a start over of) `import`. `Ok(None)`: the flag was raised.
pub fn start_over_counts(cat: &Catalog, import: ImportId, cancel: &AtomicBool) -> Result<Option<StartOverCounts>, CountsRefusal> {
    let rec = cat.import(import).ok_or(CountsRefusal::NoSuchImport)?;
    if rec.header.status.is_terminal() {
        return Err(CountsRefusal::Ended(rec.header.status));
    }
    if cat.import_is_damaged(import) {
        return Err(CountsRefusal::Damaged);
    }
    Ok(count(cat, import, &mut Ticker::new(Some(cancel))))
}

/// Whether all of `photos` are in `set`, counted item by item (`None`: the flag was raised).
fn all_in(photos: &[PhotoId], set: &HashSet<PhotoId>, t: &mut Ticker<'_>) -> Option<bool> {
    for p in photos {
        if t.tick() {
            return None;
        }
        if !set.contains(p) {
            return Some(false);
        }
    }
    Some(true)
}

/// Whether any of `photos` is in `set`, counted item by item (`None`: the flag was raised).
fn any_in(photos: &[PhotoId], set: &HashSet<PhotoId>, t: &mut Ticker<'_>) -> Option<bool> {
    for p in photos {
        if t.tick() {
            return None;
        }
        if set.contains(p) {
            return Some(true);
        }
    }
    Some(false)
}

pub(super) fn count(cat: &Catalog, import: ImportId, t: &mut Ticker<'_>) -> Option<StartOverCounts> {
    let rec = cat.import(import)?;
    let todo = left(rec.header.kind, rec.header.cursor);
    let mut c = StartOverCounts::default();
    if t.stopped() {
        return None;
    }
    let added = added_photos(rec, t)?;
    let newest = newest_fps(rec, None, t)?;

    // the photos that go
    let mut going: HashSet<PhotoId> = HashSet::new();
    if let Some((chunk, row)) = todo.remove_from {
        for (_, _, id, _) in removable_from(rec, cat, chunk, row) {
            if t.tick() {
                return None;
            }
            let Some(live) = cat.photo(id) else {
                c.photos_to_remove_gone = c.photos_to_remove_gone.saturating_add(1);
                continue;
            };
            c.photos_to_remove = c.photos_to_remove.saturating_add(1);
            if loses_changes(live, newest.get(&id).copied()) {
                c.photos_to_remove_changed_since = c.photos_to_remove_changed_since.saturating_add(1);
            }
            if cat.remote_of(id).next().is_some() {
                c.photos_to_remove_linked = c.photos_to_remove_linked.saturating_add(1);
            }
            going.insert(id);
        }
    }

    // the photos that come back
    for id in before_from(rec, todo.restore_from.0, todo.restore_from.1) {
        if t.tick() {
            return None;
        }
        match cat.photo(id) {
            // (an update of a photo the import added: nothing is put back on it, and when it has gone it was one to remove)
            _ if added.contains(&id) => {}
            None => c.photos_to_restore_gone = c.photos_to_restore_gone.saturating_add(1),
            Some(live) if changed_since(live, newest.get(&id).copied()) => {
                c.photos_kept_changed_since = c.photos_kept_changed_since.saturating_add(1);
            }
            Some(_) => c.photos_to_restore = c.photos_to_restore.saturating_add(1),
        }
    }

    // albums and stacks
    let plan = albums_plan(cat, rec, t)?;
    c.albums_kept = plan.kept.len() as u64;
    c.albums_gone = plan.gone;
    let stacks = stacks_plan(cat, rec);
    c.stacks_gone = stacks.gone;
    if todo.albums {
        c.albums_to_remove = plan.going.len() as u64;
        c.stacks_to_remove = stacks.live.len() as u64;
        // (the import puts photos into its albums that were in the library before it: they are no sign of the user)
        let ours = photos_of_rows(rec, t)?;
        for a in &plan.going {
            if t.tick() {
                return None;
            }
            // (a member that no row of the import names: the user's own)
            let holds_other = match cat.album(*a) {
                Some(al) => !all_in(&al.photos, &ours, t)?,
                None => false,
            };
            if holds_other {
                c.albums_to_remove_with_other_photos = c.albums_to_remove_with_other_photos.saturating_add(1);
            }
        }
    }

    // what is the user's: albums that hold photos that go or that the import appended, and copies made from them
    let import_albums: HashSet<_> = plan.going.iter().chain(plan.kept.iter()).copied().collect();
    let appended = if todo.strip_after.is_some() { appended_members(rec) } else { HashMap::new() };
    if !going.is_empty() || !appended.is_empty() {
        for a in cat.albums() {
            if t.tick() {
                return None;
            }
            if import_albums.contains(&a.id) || a.folder || a.smart.is_some() {
                continue;
            }
            let extra = appended.get(&a.id).filter(|_| todo.strip_after.flatten().is_none_or(|after| a.id.0 > after));
            let loses_extra = match extra {
                Some(extra) => any_in(&a.photos, extra, t)?,
                None => false,
            };
            if loses_extra || any_in(&a.photos, &going, t)? {
                c.other_albums_holding_removed = c.other_albums_holding_removed.saturating_add(1);
            }
        }
        let import_stacks: HashSet<_> = stacks.live.iter().copied().collect();
        for stack in cat.stacks() {
            if t.tick() {
                return None;
            }
            if !import_stacks.contains(&stack.id) && any_in(&stack.photos, &going, t)? {
                c.other_stacks_holding_removed = c.other_stacks_holding_removed.saturating_add(1);
            }
        }
        for p in cat.photos() {
            if t.tick() {
                return None;
            }
            if p.copy_of.is_some_and(|m| going.contains(&m)) && !going.contains(&p.id) {
                c.other_copies_of_removed = c.other_copies_of_removed.saturating_add(1);
            }
        }
    }
    Some(c)
}
