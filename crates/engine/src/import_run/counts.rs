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
//! import that has one. It says nothing of who changed it, or why: the wording to the user is "changed since", never "edited by
//! you". A photo whose `fp` cannot be worked out counts as changed (the safe direction: an updated photo is kept as it is).
//!
//! **Gone.** A photo, an album or a stack that is not in the library any more is counted apart in every group (the user
//! deleted it, or an earlier try of the start over removed it); it is never an error and is passed over by the run.

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

use lcc_catalog::imports::{ImportKind, ImportStatus};
use lcc_catalog::record::fp;
use lcc_catalog::{Catalog, PhotoId};

use super::plan::{Ticker, added_photos, albums_plan, before_from, newest_fps, removable_from, stacks_plan};
use lcc_catalog::imports::{ChunkNo, Cursor, ImportId};

/// What a Start over would do from here, in numbers. Each count says what it counts; the ones named `gone` are of records that
/// are not in the library any more.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartOverCounts {
    /// Photos the import added that are in the library, still to be removed.
    pub photos_to_remove: u64,
    /// Of those, the ones that have changed since the import (compared with the import's newest `fp` of each): they go, and
    /// what was changed goes with them.
    pub photos_to_remove_changed_since: u64,
    /// Photos the import added that are not in the library any more.
    pub photos_to_remove_gone: u64,
    /// Updated photos that are in the library and have not changed since: their version from before the import is put back.
    pub photos_to_restore: u64,
    /// Updated photos that have changed since: they keep their current version.
    pub photos_kept_changed_since: u64,
    /// Updated photos that are not in the library any more.
    pub photos_to_restore_gone: u64,
    /// Albums the import added that go (a set or an album with nothing live inside it that stays).
    pub albums_to_remove: u64,
    /// Of those, the ones that hold a photo that the import did not add: the selection and its order go with the album.
    pub albums_to_remove_with_other_photos: u64,
    /// Albums the import added that are kept, because a live album inside them stays (and the folders above those).
    pub albums_kept: u64,
    /// Albums the import added that are not in the library any more.
    pub albums_gone: u64,
    /// Stacks the import added that go.
    pub stacks_to_remove: u64,
    /// Stacks the import added that are not in the library any more.
    pub stacks_gone: u64,
    /// Albums that the import did not add (the user's own, or an older import's) that hold photos that go.
    pub other_albums_holding_removed: u64,
    /// Virtual copies that the import did not add, made from photos that go.
    pub other_copies_of_removed: u64,
}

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
struct Left {
    /// Albums and stacks still to remove.
    albums: bool,
    /// Where the photos still to remove begin (`None`: none are left).
    remove_from: Option<(ChunkNo, u64)>,
    /// Where the photos still to restore begin.
    restore_from: (ChunkNo, u64),
}

fn left(kind: ImportKind, cursor: Cursor) -> Left {
    let all = Left { albums: true, remove_from: Some((0, 0)), restore_from: (0, 0) };
    if kind == ImportKind::Import {
        return all;
    }
    match cursor {
        Cursor::StripAlbums { .. } => Left { albums: false, ..all },
        Cursor::RemovePhotos { chunk, row } => Left { albums: false, remove_from: Some((chunk, row)), restore_from: (0, 0) },
        Cursor::RestorePhotos { chunk, index } => Left { albums: false, remove_from: None, restore_from: (chunk, index) },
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
    // whether the live record is what the import's newest row says: if not, it changed since
    let unchanged = |id: PhotoId| -> bool {
        cat.photo(id).is_some_and(|p| fp(p).ok().is_some_and(|now| newest.get(&id) == Some(&now)))
    };

    // the photos that go
    let mut going: HashSet<PhotoId> = HashSet::new();
    if let Some((chunk, row)) = todo.remove_from {
        for (_, _, id, live) in removable_from(rec, cat, chunk, row) {
            if t.tick() {
                return None;
            }
            if !live {
                c.photos_to_remove_gone = c.photos_to_remove_gone.saturating_add(1);
                continue;
            }
            c.photos_to_remove = c.photos_to_remove.saturating_add(1);
            if !unchanged(id) {
                c.photos_to_remove_changed_since = c.photos_to_remove_changed_since.saturating_add(1);
            }
            going.insert(id);
        }
    }

    // the photos that come back
    for id in before_from(rec, todo.restore_from.0, todo.restore_from.1) {
        if t.tick() {
            return None;
        }
        if cat.photo(id).is_none() {
            c.photos_to_restore_gone = c.photos_to_restore_gone.saturating_add(1);
        } else if added.contains(&id) {
            // (an update of a photo the import added: nothing is put back on it)
        } else if unchanged(id) {
            c.photos_to_restore = c.photos_to_restore.saturating_add(1);
        } else {
            c.photos_kept_changed_since = c.photos_kept_changed_since.saturating_add(1);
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
        for a in &plan.going {
            if t.tick() {
                return None;
            }
            // (a member that the import did not add: the user's own)
            let holds_other = match cat.album(*a) {
                Some(al) => !all_in(&al.photos, &added, t)?,
                None => false,
            };
            if holds_other {
                c.albums_to_remove_with_other_photos = c.albums_to_remove_with_other_photos.saturating_add(1);
            }
        }
    }

    // what is the user's: albums that hold photos that go, and copies made from them
    let import_albums: HashSet<_> = plan.going.iter().chain(plan.kept.iter()).copied().collect();
    if !going.is_empty() {
        for a in cat.albums() {
            if t.tick() {
                return None;
            }
            if import_albums.contains(&a.id) || a.folder || a.smart.is_some() {
                continue;
            }
            if any_in(&a.photos, &going, t)? {
                c.other_albums_holding_removed = c.other_albums_holding_removed.saturating_add(1);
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
