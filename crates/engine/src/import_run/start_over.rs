//! Start over: take back what an import did, one turn at a time.
//!
//! A [`StartOverRun`] is a state machine that a frame loop steps ([`StartOverRun::step`]), as an import's [`super::Run`] is, with
//! the same vocabulary ([`End`], [`StatusWritten`], [`Wait`]) and the same ending code ([`super::ending`]). **One step lands at
//! most one turn** ([`Session::chunk_turn`] or [`Session::terminal_turn`]).
//!
//! # Beginning
//!
//! [`Session::begin_start_over`] is refused, typed ([`StartOverRefusal`]), for an import that is unknown, over (`Complete`,
//! `Forgotten`), damaged, already a start over (its own entry is [`Session::continue_start_over`]), when a run is active or the
//! library is not on disk, and without the caller's confirmation (the counts that are shown before it are
//! [`super::start_over_counts`]). Then the run begins with a logged `ImportStatus(Running)` and a checkpoint, and a zero-row
//! `ImportChunk` that switches the record's kind to start over with the cursor `RemoveAlbums`. A start over needs no source and
//! no stamp check. [`Session::continue_import`] keeps refusing a start over, typed; [`Session::continue_start_over`] goes on
//! from the stored cursor, beginning with status `Running` and a checkpoint.
//!
//! # The four phases
//!
//! Each turn is one chunk turn with an `ImportChunk` that holds no rows: the new cursor, and the ops, at most
//! [`TURN_ROWS`] records. **The ops are made inside the turn, from the live catalog** (the closure bind runs in): nothing is
//! held while the run waits, so a photo or an album the user deleted meanwhile is simply passed over. A phase that has nothing
//! left is advanced by a turn of its own (zero ops), as an import's phases are.
//!
//! 1. `RemoveAlbums` (no cursor): the labels the import set (`before.labels`) back to what was there, where they are still the
//!    ones it set ([`super::plan::labels_plan`]); the stacks the import added, and the albums it added, children before parents. An album with
//!    a live album inside it that is not going stays, and so do the folders above it ([`super::plan::albums_plan`]). The list is
//!    worked out again every turn from the rows and the live catalog, so it shrinks every turn and ends.
//! 2. `StripAlbums { after }`: for every other album that has something to take out, one `SetAlbumPhotos` without the photos the
//!    import added and without the members it appended to an album that was there (`before.albums`). An album is one unit, never
//!    split. Smart albums and folders are left alone. A photo the user had in the album before, or put there since, stays.
//! 3. `RemovePhotos { chunk, row }`: the added photos, through `Catalog::delete_photos_permanently_ops` (the op the app's
//!    Delete Permanently makes): out of every album and stack, remote links and previews with them. **Nothing on
//!    disk is touched**: the originals stay where they are. A row that is `skipped`, or not `added`, is not one; a photo that is
//!    not in the library any more is passed over and counted. **A user's virtual copy of a photo that goes stays, as it does
//!    when the app deletes a photo permanently** (the app's own `photo.deletePermanently` and `library.emptyRecentlyDeleted`
//!    make the same op and do not look at copies): its `copy_of` then names a photo that is not there.
//! 4. `RestorePhotos { chunk, index }`: the before-images in chunk order, one group unpacked at a time (a turn's border may fall
//!    inside a group), positioned by `BeforeChunk::locate`, never by dividing by the group size. A photo that is gone from the
//!    library, or that the import added, is passed over. A photo whose live `fp` is the `fp` of the newest row of the import for
//!    it is replaced by `restored(before, live)` (`replace_photo_ops`: one record, as an update puts it), and its camera profile
//!    id is moved through the shared store's recorded rename map when the library uses the store and was merged into it after
//!    the import began (`Session::library_profile_remap_since`). Any other photo keeps its current version. **A photo behind the cursor is never judged again**: restored, its `fp` is the
//!    before-image's, which is not what the import's row says.
//!
//! A group that does not unpack, or does not hold exactly its photos, ends the run `Failed(Internal)` before anything of that
//! group is restored (the groups before it in the same turn are applied first, then the next step meets the group), and the
//! record is kept: Forget is the way out. The same for a removal or a restore that the catalog refuses: there is no search for
//! the record, the import record is kept whole.
//!
//! # The end
//!
//! After the last phase the final counts are worked out by comparing the live records with the before-images, in steps of their
//! own (no turn): a cursor cannot give them after an interruption. Then `terminal_turn(ImportDrop)`. **No exceptions file is
//! written** by a start over. An ending that is not durable is `Failed(kind)` with no status written (the record is gone from
//! memory already).
//!
//! # What the counts are
//!
//! [`OverCounts`] is what **this run** did (a run that goes on after an interruption counts from where it began; the sum over the
//! runs of an interrupted start over is what an uninterrupted one counts). [`OverFinal`] is worked out from the state at the
//! end and is the same whether the start over was interrupted or not.
//!
//! # Every [`TurnOutcome`]
//!
//! | outcome | what the run does |
//! |---|---|
//! | `Landed` | the cursor moves, the turn's counts are added |
//! | `Queued` | not a chunk's outcome: `Failed(Internal)` |
//! | `Wait(w)` | `OverStep::Waits(w)`; nothing is kept (the turn is made again from the live catalog) |
//! | `Refused(NotRunning)` | the library was closed or opened again: `End::Interrupted`, nothing written |
//! | `Refused(NotReady(kind))` | nothing was applied: `Failed(kind)` |
//! | `Refused(NotAnEnding)` | `Failed(Internal)` |
//! | `Refused(Rejected(_))` | a group that did not unpack, an op the catalog refused, a panic in the plan: `Failed(Internal)`; or, in `RestorePhotos`, nothing left to do: the final counts |
//! | `NotDurable(kind)` of a chunk | `Failed(kind)`, the status is written |
//! | `NotDurable(kind)` of the ending | `Failed(kind)` and **no status** |
//! | `Torn(t)` | `End::Torn(t)`, nothing written |

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use lcc_catalog::imports::{
    BeforeChunk, ChunkNo, ChunkRows, Cursor, ExceptionChunk, FailKind, ImportChunk, ImportId, ImportKind, ImportRecord, ImportStatus, Phase,
};
use lcc_catalog::record::{fp, restored};
use lcc_catalog::{AlbumId, Catalog, CatalogError, Op, Photo, PhotoId};

use super::begin::Cannot;
use super::ending::{Closed, Core, Steps, ride_out};
use super::plan::{
    Ticker, added_photos, albums_plan, appended_members, before_ids, changed_since, labels_plan, newest_fps, removable_from, stacks_plan, stripped,
};
use super::{End, StatusWritten};
use crate::Session;
use crate::before_group::{GroupError, unpack_group};
use crate::import_turn::{Refusal, TurnHost, TurnOutcome, Wait};

/// How many records a turn of a start over holds at most.
pub const TURN_ROWS: usize = super::CHUNK_ROWS;

/// Why a start over cannot begin, or go on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartOverRefusal {
    Cannot(Cannot),
    /// There is no such import in the library.
    Unknown,
    /// It is over: `Complete` or `Forgotten`.
    Ended(ImportStatus),
    /// A stored value of it could not be read: Forget is the way out.
    Damaged,
    /// [`Session::begin_start_over`] of a start over that was begun: [`Session::continue_start_over`] goes on with it.
    AlreadyStartOver,
    /// [`Session::continue_start_over`] of an import that is not a start over.
    NotStartOver,
    /// The caller did not say that the user confirmed (the counts come first: [`super::start_over_counts`]).
    NeedsConfirmation,
}

/// What this run did, in numbers (see the module docs: per run).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverCounts {
    /// Turns that landed (a phase's advance is one).
    pub turns: u64,
    pub stacks_removed: u64,
    pub albums_removed: u64,
    /// Albums that had photos taken out.
    pub albums_stripped: u64,
    pub photos_removed: u64,
    /// Added photos found gone from the library when their turn came.
    pub photos_already_gone: u64,
    /// Labels of folders and collections put back to what they were.
    pub labels_restored: u64,
    /// Photos put back (this run's turns).
    pub photos_restored: u64,
    /// Updated photos the turns of this run found changed since, which keep their current version.
    pub photos_kept_changed_since: u64,
    /// Updated photos the turns of this run found gone from the library.
    pub photos_restore_gone: u64,
}

impl OverCounts {
    fn add(&mut self, t: &TurnTally) {
        self.stacks_removed = self.stacks_removed.saturating_add(t.stacks_removed);
        self.albums_removed = self.albums_removed.saturating_add(t.albums_removed);
        self.albums_stripped = self.albums_stripped.saturating_add(t.albums_stripped);
        self.photos_removed = self.photos_removed.saturating_add(t.photos_removed);
        self.photos_already_gone = self.photos_already_gone.saturating_add(t.photos_already_gone);
        self.labels_restored = self.labels_restored.saturating_add(t.labels_restored);
        self.photos_restored = self.photos_restored.saturating_add(t.restored);
        self.photos_kept_changed_since = self.photos_kept_changed_since.saturating_add(t.kept);
        self.photos_restore_gone = self.photos_restore_gone.saturating_add(t.restore_gone);
    }
}

/// What the state at the end says of the updated photos and the albums: the same whether the start over was interrupted or not.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverFinal {
    /// Updated photos whose record is the before-image's now.
    pub restored: u64,
    /// Updated photos that changed since and keep their current version.
    pub kept_changed_since: u64,
    /// Updated photos that are not in the library.
    pub passed_over_gone: u64,
    /// Albums the import added that stay: a live album inside them stays.
    pub albums_kept: u64,
    /// Photos the import added that are not in the library now: over all the runs, and with what the user deleted before.
    pub removed: u64,
}

/// The result of a start over.
#[derive(Clone, Debug, PartialEq)]
pub struct OverEnded {
    pub import: ImportId,
    pub end: End,
    /// Whether the status says how it ended (`Written`: the ending landed, or `Cancelled`/`Failed` is queued).
    pub status: StatusWritten,
    pub counts: OverCounts,
    /// Worked out at the end: `None` when the run ended before that.
    pub result: Option<OverFinal>,
}

/// What a step did, when it did something.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverProgress {
    /// The status `Running` and the first checkpoint landed.
    Resumed,
    /// The record is a start over now.
    Switched,
    /// A turn of a phase landed, with this many ops.
    Turn { phase: Phase, ops: usize },
    /// A phase that had nothing left advanced to this one.
    Advanced { to: Phase },
    /// A stretch of the final counts was worked out.
    Counting,
}

/// What one step of a start over returns.
#[derive(Clone, Debug, PartialEq)]
pub enum OverStep {
    /// Nothing was done: step again at the next frame.
    Waits(Wait),
    Progress(OverProgress),
    Ended(OverEnded),
}

/// What one turn did, kept until it lands.
#[derive(Clone, Debug, Default)]
struct TurnTally {
    stacks_removed: u64,
    albums_removed: u64,
    albums_stripped: u64,
    photos_removed: u64,
    photos_already_gone: u64,
    labels_restored: u64,
    restored: u64,
    kept: u64,
    restore_gone: u64,
}

/// Why a turn could not be worked out. Nothing reads the text.
#[derive(Debug)]
enum Fault {
    /// A group of before-images that does not unpack or does not hold its photos.
    Group(GroupError),
    Internal(String),
}

/// A fault point of the plan (only with `test-support`).
macro_rules! point {
    ($name:literal) => {
        #[cfg(any(test, feature = "test-support"))]
        if lcc_catalog::fault::hit($name).is_some() {
            return Err(Fault::Internal(concat!("fault point ", $name).into()));
        }
    };
}

/// What the rows say, built once per run (the rows of an import never change while it is started over) and kept while it waits:
/// nothing in it is a plan of what to do to the library.
#[derive(Default)]
struct Cache {
    /// The photos the import added, and what it appended to albums that were there.
    strip: Option<(HashSet<PhotoId>, HashMap<AlbumId, HashSet<PhotoId>>)>,
    restore: Option<RestoreCache>,
}

struct RestoreCache {
    /// The newest `fp` of the import's rows, for the photos that have a before-image.
    fps: HashMap<PhotoId, u64>,
    /// Of those, the ones the import added too (none, in a record that was made by this importer).
    added: HashSet<PhotoId>,
}

impl Cache {
    fn strip(&mut self, rec: &ImportRecord) -> Result<&(HashSet<PhotoId>, HashMap<AlbumId, HashSet<PhotoId>>), Fault> {
        if self.strip.is_none() {
            let added = added_photos(rec, &mut Ticker::new(None)).ok_or_else(|| Fault::Internal("stopped".into()))?;
            self.strip = Some((added, appended_members(rec)));
        }
        self.strip.as_ref().ok_or_else(|| Fault::Internal("no cache".into()))
    }

    fn restore(&mut self, rec: &ImportRecord) -> Result<&RestoreCache, Fault> {
        if self.restore.is_none() {
            let ids = before_ids(rec);
            let mut t = Ticker::new(None);
            let fps = newest_fps(rec, Some(&ids), &mut t).ok_or_else(|| Fault::Internal("stopped".into()))?;
            let mut added = added_photos(rec, &mut t).ok_or_else(|| Fault::Internal("stopped".into()))?;
            added.retain(|p| ids.contains(p));
            self.restore = Some(RestoreCache { fps, added });
        }
        self.restore.as_ref().ok_or_else(|| Fault::Internal("no cache".into()))
    }
}

/// What the plan of one turn is.
struct Plan {
    ops: Vec<Op>,
    /// Where the import stands after the ops.
    next: Cursor,
    /// Nothing of the phase is left after the ops.
    exhausted: bool,
    tally: TurnTally,
}

/// The first cursor of the phase after the one `cursor` is in (`None`: the last phase, or not a start over's).
fn advance_from(cursor: Cursor) -> Option<Cursor> {
    match cursor {
        Cursor::RemoveAlbums => Some(Cursor::StripAlbums { after: None }),
        Cursor::StripAlbums { .. } => Some(Cursor::RemovePhotos { chunk: 0, row: 0 }),
        Cursor::RemovePhotos { .. } => Some(Cursor::RestorePhotos { chunk: 0, index: 0 }),
        _ => None,
    }
}

// ---- the plans

fn plan_remove_albums(cat: &Catalog, rec: &ImportRecord, limit: usize) -> Result<Plan, Fault> {
    let stacks = stacks_plan(cat, rec);
    let albums = albums_plan(cat, rec, &mut Ticker::new(None)).ok_or_else(|| Fault::Internal("stopped".into()))?;
    let labels = labels_plan(cat, rec);
    let mut ops: Vec<Op> = labels.iter().take(limit).cloned().collect();
    let mut tally = TurnTally { labels_restored: ops.len() as u64, ..TurnTally::default() };
    for s in stacks.live.iter().take(limit.saturating_sub(ops.len())) {
        ops.push(Op::RemoveStack { id: *s });
        tally.stacks_removed = tally.stacks_removed.saturating_add(1);
    }
    let room = limit.saturating_sub(ops.len());
    // (deepest first: a folder's turn comes after everything inside it, also across turns)
    for a in albums.going.iter().take(room) {
        ops.push(Op::RemoveAlbum { id: *a });
        tally.albums_removed = tally.albums_removed.saturating_add(1);
    }
    let exhausted = labels.len().saturating_add(stacks.live.len()).saturating_add(albums.going.len()) <= limit;
    Ok(Plan { ops, next: Cursor::RemoveAlbums, exhausted, tally })
}

fn plan_strip_albums(cat: &Catalog, rec: &ImportRecord, cache: &mut Cache, after: Option<u64>, limit: usize) -> Result<Plan, Fault> {
    let (going, appended) = cache.strip(rec)?;
    let mut ops = Vec::new();
    let mut last = after;
    let mut exhausted = true;
    for a in cat.albums().filter(|a| after.is_none_or(|x| a.id.0 > x)) {
        let Some(list) = stripped(a, going, appended) else { continue };
        if ops.len() >= limit {
            exhausted = false;
            break;
        }
        ops.push(Op::SetAlbumPhotos { id: a.id, photos: list });
        last = Some(a.id.0);
    }
    let tally = TurnTally { albums_stripped: ops.len() as u64, ..TurnTally::default() };
    Ok(Plan { ops, next: Cursor::StripAlbums { after: last }, exhausted, tally })
}

fn plan_remove_photos(cat: &Catalog, rec: &ImportRecord, chunk: ChunkNo, row: u64, limit: usize) -> Result<Plan, Fault> {
    let mut ids: Vec<PhotoId> = Vec::new();
    // (gone rows are counted with the turn that moves the cursor past them, not with one that stops before them)
    let (mut gone, mut pending) = (0u64, 0u64);
    let mut next = (chunk, row);
    let mut exhausted = true;
    for (no, i, id, live) in removable_from(rec, cat, chunk, row) {
        if !live {
            pending = pending.saturating_add(1);
            continue;
        }
        if ids.len() >= limit {
            exhausted = false;
            break;
        }
        ids.push(id);
        next = (no, (i as u64).saturating_add(1));
        gone = gone.saturating_add(std::mem::take(&mut pending));
    }
    if exhausted {
        gone = gone.saturating_add(pending);
    }
    let ops = if ids.is_empty() { Vec::new() } else { vec![cat.delete_photos_permanently_ops(&ids)] };
    let tally = TurnTally { photos_removed: ids.len() as u64, photos_already_gone: gone, ..TurnTally::default() };
    Ok(Plan { ops, next: Cursor::RemovePhotos { chunk: next.0, row: next.1 }, exhausted, tally })
}

/// Where a walk over the before-images stopped.
struct Walked {
    next: (ChunkNo, u64),
    exhausted: bool,
}

/// Call `f` for the photos of the before-images from the `index`th through chunk `chunk` on, in order, at most `limit` of them,
/// one group unpacked at a time, each group positioned by [`BeforeChunk::locate`]. A group that does not unpack ends the walk
/// before it, if photos were walked before it ([`Walked::exhausted`] is false and `next` is the group's first photo): the next
/// walk meets it first and fails. A group that is the first thing met is [`Fault::Group`].
fn walk(rec: &ImportRecord, chunk: ChunkNo, index: u64, limit: usize, mut f: impl FnMut(&Photo) -> Result<(), Fault>) -> Result<Walked, Fault> {
    let mut examined = 0usize;
    let mut next = (chunk, index);
    for (no, bc) in rec.before.range(chunk..) {
        let mut pos = if *no == chunk { index } else { 0 };
        while let Some((gi, off)) = bc.locate(pos) {
            if examined >= limit {
                return Ok(Walked { next: (*no, pos), exhausted: false });
            }
            let group = bc.groups.get(gi).ok_or_else(|| Fault::Internal("a located group is not there".into()))?;
            let photos = match unpack_group(group) {
                Ok(p) => p,
                Err(e) if examined == 0 => return Err(Fault::Group(e)),
                Err(_) => return Ok(Walked { next: (*no, pos), exhausted: false }),
            };
            for photo in photos.iter().skip(off) {
                if examined >= limit {
                    return Ok(Walked { next: (*no, pos), exhausted: false });
                }
                f(photo)?;
                examined = examined.saturating_add(1);
                pos = pos.saturating_add(1);
            }
        }
        next = (*no, pos);
    }
    Ok(Walked { next, exhausted: true })
}

fn plan_restore(
    cat: &Catalog,
    rec: &ImportRecord,
    cache: &mut Cache,
    (chunk, index): (ChunkNo, u64),
    limit: usize,
    remap: Option<&BTreeMap<String, String>>,
) -> Result<Plan, Fault> {
    let cache = cache.restore(rec)?;
    let mut ops = Vec::new();
    let mut tally = TurnTally::default();
    let walked = walk(rec, chunk, index, limit, |before| {
        // (a photo the import added was removed, not restored: its update is not one of the gone)
        if cache.added.contains(&before.id) {
            return Ok(());
        }
        let Some(live) = cat.photo(before.id) else {
            tally.restore_gone = tally.restore_gone.saturating_add(1);
            return Ok(());
        };
        // (compared with the record as the import's newest touch of it left it)
        if changed_since(live, cache.fps.get(&before.id).copied()) {
            tally.kept = tally.kept.saturating_add(1);
            return Ok(());
        }
        let mut merged = restored(before, live).map_err(|e| Fault::Internal(e.to_string()))?;
        if let Some(moved) = remap.and_then(|m| crate::app_store::moved_profile(&merged.develop, m)) {
            merged.develop = std::sync::Arc::new(moved);
        }
        ops.push(cat.replace_photo_ops(merged).map_err(|e| Fault::Internal(e.to_string()))?);
        tally.restored = tally.restored.saturating_add(1);
        Ok(())
    })?;
    Ok(Plan { ops, next: Cursor::RestorePhotos { chunk: walked.next.0, index: walked.next.1 }, exhausted: walked.exhausted, tally })
}

fn plan_phase(
    cat: &Catalog,
    import: ImportId,
    cursor: Cursor,
    cache: &mut Cache,
    limit: usize,
    remap: Option<&BTreeMap<String, String>>,
) -> Result<Plan, Fault> {
    point!("startover.plan");
    let rec = cat.import(import).ok_or_else(|| Fault::Internal("the import is not in the library".into()))?;
    match cursor {
        Cursor::RemoveAlbums => plan_remove_albums(cat, rec, limit),
        Cursor::StripAlbums { after } => plan_strip_albums(cat, rec, cache, after, limit),
        Cursor::RemovePhotos { chunk, row } => plan_remove_photos(cat, rec, chunk, row, limit),
        Cursor::RestorePhotos { chunk, index } => plan_restore(cat, rec, cache, (chunk, index), limit, remap),
        other => Err(Fault::Internal(format!("the cursor {other:?} is not a start over's"))),
    }
}

// ---- the run

enum State {
    /// The status `Running` and a checkpoint.
    Resume,
    /// The record becomes a start over.
    Switch,
    /// The turns of the phases, from the cursor.
    Work,
    /// The final counts, in steps without a turn.
    Count,
    /// `ImportDrop`.
    Terminal,
    Over,
}

/// Where the final counts stand.
#[derive(Default)]
struct Counting {
    at: (ChunkNo, u64),
    acc: OverFinal,
}

/// What bind left behind in a turn.
#[derive(Default)]
struct Bound {
    fault: Option<Fault>,
    /// Nothing is left to do: the last phase has nothing left.
    finished: bool,
    tally: TurnTally,
    /// The cursor the turn leaves the import at.
    after: Option<Cursor>,
    advanced: bool,
}

/// One start over.
pub struct StartOverRun {
    core: Core,
    state: State,
    /// Where the import stands (the stored cursor, after each turn).
    cursor: Cursor,
    turn_rows: usize,
    counts: OverCounts,
    counting: Counting,
    result: Option<OverFinal>,
    cancel: bool,
    end: Option<OverEnded>,
    cache: Cache,
}

impl Session {
    fn start_over_checks(&self, import: ImportId) -> Result<std::sync::Arc<ImportRecord>, StartOverRefusal> {
        if self.import_active() {
            return Err(StartOverRefusal::Cannot(Cannot::RunActive));
        }
        if self.catalog_dir().is_none() {
            return Err(StartOverRefusal::Cannot(Cannot::NotOnDisk));
        }
        let rec = self.catalog.import(import).cloned().ok_or(StartOverRefusal::Unknown)?;
        if rec.header.status.is_terminal() {
            return Err(StartOverRefusal::Ended(rec.header.status));
        }
        if self.catalog.import_is_damaged(import) {
            return Err(StartOverRefusal::Damaged);
        }
        Ok(rec)
    }

    fn new_start_over(&mut self, import: ImportId, state: State, cursor: Cursor) -> Result<StartOverRun, StartOverRefusal> {
        let guard = self.begin_import_run().map_err(|_| StartOverRefusal::Cannot(Cannot::RunActive))?;
        Ok(StartOverRun {
            core: Core { guard, id: import },
            state,
            cursor,
            turn_rows: TURN_ROWS,
            counts: OverCounts::default(),
            counting: Counting::default(),
            result: None,
            cancel: false,
            end: None,
            cache: Cache::default(),
        })
    }

    /// Begin a start over of `import`: it takes back what the import added and puts back what it updated and the user has not
    /// changed since. `confirmed` is the caller's word that the user was shown the counts ([`super::start_over_counts`]) and
    /// said yes. Refused, typed ([`StartOverRefusal`]), otherwise.
    pub fn begin_start_over(&mut self, import: ImportId, confirmed: bool) -> Result<StartOverRun, StartOverRefusal> {
        let rec = self.start_over_checks(import)?;
        if rec.header.kind == ImportKind::StartOver {
            return Err(StartOverRefusal::AlreadyStartOver);
        }
        if !confirmed {
            return Err(StartOverRefusal::NeedsConfirmation);
        }
        self.new_start_over(import, State::Resume, rec.header.cursor)
    }

    /// Go on with a start over that was begun and not finished (interrupted, cancelled or failed), from its stored cursor.
    pub fn continue_start_over(&mut self, import: ImportId) -> Result<StartOverRun, StartOverRefusal> {
        let rec = self.start_over_checks(import)?;
        if rec.header.kind != ImportKind::StartOver {
            return Err(StartOverRefusal::NotStartOver);
        }
        let cursor = rec.header.cursor;
        // (a start over that was stopped while it counted has all its photos behind it: the counting begins again)
        self.new_start_over(import, State::Resume, cursor)
    }
}

impl Steps for StartOverRun {
    const NAME: &'static str = "a start over step";
    type Step = OverStep;

    fn core(&self) -> &Core {
        &self.core
    }

    fn over(&self) -> Option<OverStep> {
        self.end.clone().map(OverStep::Ended)
    }

    fn cancel_wanted(&self) -> bool {
        self.cancel
    }

    fn close(&mut self, _: &Session, closed: Closed) -> OverStep {
        self.ended(closed.end, closed.status)
    }
}

impl StartOverRun {
    pub fn import(&self) -> ImportId {
        self.core.id
    }

    pub fn counts(&self) -> &OverCounts {
        &self.counts
    }

    /// Cancel at the next step (between two turns): the start over ends `Cancelled`, and what landed stays; a continue goes on.
    pub fn cancel(&mut self) {
        self.cancel = true;
    }

    pub fn is_over(&self) -> bool {
        self.end.is_some()
    }

    /// For tests: take turns of at most `rows` records.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_turn_rows(&mut self, rows: usize) {
        self.turn_rows = rows.max(1);
    }

    fn ended(&mut self, end: End, status: StatusWritten) -> OverStep {
        let e = OverEnded { import: self.core.id, end, status, counts: self.counts.clone(), result: self.result.clone() };
        self.state = State::Over;
        self.end = Some(e.clone());
        OverStep::Ended(e)
    }

    fn fail(&mut self, s: &mut Session, host: TurnHost, kind: FailKind) -> OverStep {
        let c = self.core.fail(s, host, kind);
        self.close(s, c)
    }

    fn after_other(&mut self, s: &mut Session, host: TurnHost, outcome: TurnOutcome) -> OverStep {
        let c = self.core.after_other(s, host, outcome);
        self.close(s, c)
    }

    /// Do the next thing: at most one turn lands. When the run ends it lets go of the library at once.
    pub fn step(&mut self, s: &mut Session, host: TurnHost) -> OverStep {
        self.stepped(s, host, |run, s| run.step_logic(s, host))
    }

    /// Step until the run is over (for a caller inside a command): a backup that runs is waited for; a wait that this thread
    /// cannot end (an interaction, another command) is returned.
    pub fn drive(&mut self, s: &mut Session, host: TurnHost) -> Result<OverEnded, Wait> {
        self.drive_until(s, host, &AtomicBool::new(false), &mut |_| {})
    }

    /// [`StartOverRun::drive`], cancelled between two turns once `stop` is set. `each` is told of every step that did something,
    /// with what the run has done.
    pub fn drive_until(&mut self, s: &mut Session, host: TurnHost, stop: &AtomicBool, each: &mut dyn FnMut(&OverCounts)) -> Result<OverEnded, Wait> {
        loop {
            if stop.load(Ordering::Relaxed) {
                self.cancel();
            }
            match self.step(s, host) {
                OverStep::Ended(e) => return Ok(e),
                OverStep::Waits(w) => ride_out(s, w)?,
                OverStep::Progress(_) => each(&self.counts),
            }
        }
    }

    fn step_logic(&mut self, s: &mut Session, host: TurnHost) -> OverStep {
        match std::mem::replace(&mut self.state, State::Over) {
            State::Resume => self.step_resume(s, host),
            State::Switch => self.step_switch(s, host),
            State::Work => self.step_work(s, host),
            State::Count => self.step_count(s, host),
            State::Terminal => self.step_terminal(s, host),
            State::Over => self.fail(s, host, FailKind::Internal),
        }
    }

    fn step_resume(&mut self, s: &mut Session, host: TurnHost) -> OverStep {
        match s.set_import_status(&self.core.guard, host, self.core.id, ImportStatus::Running, true) {
            TurnOutcome::Landed | TurnOutcome::Queued => {
                let is_over = s.catalog.import(self.core.id).is_some_and(|r| r.header.kind == ImportKind::StartOver);
                self.state = if is_over { State::Work } else { State::Switch };
                OverStep::Progress(OverProgress::Resumed)
            }
            TurnOutcome::Wait(w) => {
                self.state = State::Resume;
                OverStep::Waits(w)
            }
            other => self.after_other(s, host, other),
        }
    }

    /// The zero-row chunk that makes the record a start over, at `RemoveAlbums`.
    fn step_switch(&mut self, s: &mut Session, host: TurnHost) -> OverStep {
        let id = self.core.id;
        let outcome = s.chunk_turn(&self.core.guard, host, |_| Ok(Op::Batch { ops: vec![chunk_op(id, Cursor::RemoveAlbums)] }));
        match outcome {
            TurnOutcome::Landed => {
                self.cursor = Cursor::RemoveAlbums;
                self.counts.turns = self.counts.turns.saturating_add(1);
                self.state = State::Work;
                OverStep::Progress(OverProgress::Switched)
            }
            TurnOutcome::Wait(w) => {
                self.state = State::Switch;
                OverStep::Waits(w)
            }
            other => self.after_other(s, host, other),
        }
    }

    /// One turn of the phase the cursor is in. The ops are made inside the turn, from the live catalog.
    fn step_work(&mut self, s: &mut Session, host: TurnHost) -> OverStep {
        self.state = State::Work;
        let (id, limit, cursor) = (self.core.id, self.turn_rows, self.cursor);
        // (the before-images are from after the import began: the ids the store renamed before that are not theirs)
        let remap = match cursor {
            Cursor::RestorePhotos { .. } => s.catalog.import(id).and_then(|r| s.library_profile_remap_since(&r.header.started)),
            _ => None,
        };
        let mut bound = Bound::default();
        let outcome = {
            let cache = &mut self.cache;
            let b = &mut bound;
            s.chunk_turn(&self.core.guard, host, |cat| {
                let plan = match plan_phase(cat, id, cursor, cache, limit, remap.as_ref()) {
                    Ok(p) => p,
                    Err(f) => {
                        b.fault = Some(f);
                        return Err(CatalogError::Invalid("the start over could not be worked out".into()));
                    }
                };
                b.tally = plan.tally.clone();
                let after = if plan.ops.is_empty() && plan.exhausted {
                    match advance_from(cursor) {
                        Some(next) => {
                            b.advanced = true;
                            next
                        }
                        None => {
                            b.finished = true;
                            return Err(CatalogError::Invalid("nothing is left to do".into()));
                        }
                    }
                } else {
                    plan.next
                };
                b.after = Some(after);
                let mut all = Vec::with_capacity(plan.ops.len().saturating_add(1));
                all.push(chunk_op(id, after));
                all.extend(plan.ops);
                Ok(Op::Batch { ops: all })
            })
        };
        match outcome {
            TurnOutcome::Landed => {
                let (phase, ops) = (cursor.phase(), bound.tally.clone());
                self.counts.add(&ops);
                self.counts.turns = self.counts.turns.saturating_add(1);
                let after = bound.after.unwrap_or(cursor);
                self.cursor = after;
                if bound.advanced {
                    return OverStep::Progress(OverProgress::Advanced { to: after.phase() });
                }
                let n = [ops.labels_restored, ops.stacks_removed, ops.albums_removed, ops.albums_stripped, ops.photos_removed, ops.restored]
                    .iter()
                    .fold(0u64, |n, k| n.saturating_add(*k));
                OverStep::Progress(OverProgress::Turn { phase, ops: usize::try_from(n).unwrap_or(usize::MAX) })
            }
            TurnOutcome::Wait(w) => OverStep::Waits(w),
            TurnOutcome::Refused(Refusal::Rejected(_)) if bound.finished && bound.fault.is_none() => {
                self.counts.add(&bound.tally);
                self.state = State::Count;
                self.counting = Counting::default();
                // (from the start: a photo is counted once, and what is behind the cursor is restored or was passed over)
                OverStep::Progress(OverProgress::Counting)
            }
            TurnOutcome::Refused(Refusal::Rejected(e)) => {
                match &bound.fault {
                    Some(Fault::Group(g)) => log::error!("start over: a group of before-images could not be used: {g}"),
                    Some(Fault::Internal(why)) => log::error!("start over: a turn could not be worked out: {why}"),
                    None => log::error!("start over: the catalog refused a turn: {e}"),
                }
                self.fail(s, host, FailKind::Internal)
            }
            other => self.after_other(s, host, other),
        }
    }

    /// A stretch of the final counts: the live records against the before-images (no turn).
    fn step_count(&mut self, s: &mut Session, host: TurnHost) -> OverStep {
        self.state = State::Count;
        let Some(rec) = s.catalog.import(self.core.id).cloned() else { return self.fail(s, host, FailKind::Internal) };
        let cat = &s.catalog;
        let added = match self.cache.restore(&rec) {
            Ok(c) => &c.added,
            Err(f) => {
                log::error!("start over: the counts could not begin: {f:?}");
                return self.fail(s, host, FailKind::Internal);
            }
        };
        let mut acc = self.counting.acc.clone();
        let walked = walk(&rec, self.counting.at.0, self.counting.at.1, self.turn_rows, |before| {
            match cat.photo(before.id) {
                _ if added.contains(&before.id) => {}
                None => acc.passed_over_gone = acc.passed_over_gone.saturating_add(1),
                // (the record is the before-image's, as far as an import compares: it was put back, or never needed to be)
                Some(live) if !changed_since(live, fp(before).ok()) => acc.restored = acc.restored.saturating_add(1),
                Some(_) => acc.kept_changed_since = acc.kept_changed_since.saturating_add(1),
            }
            Ok(())
        });
        match walked {
            Err(f) => {
                log::error!("start over: the final counts could not be worked out: {f:?}");
                self.fail(s, host, FailKind::Internal)
            }
            Ok(w) => {
                self.counting = Counting { at: w.next, acc };
                if w.exhausted {
                    let kept = albums_plan(cat, &rec, &mut Ticker::new(None)).map_or(0, |p| p.kept.len() as u64);
                    let mut done = self.counting.acc.clone();
                    done.albums_kept = kept;
                    done.removed = removable_from(&rec, cat, 0, 0).filter(|(_, _, _, live)| !live).count() as u64;
                    self.result = Some(done);
                    self.state = State::Terminal;
                } else {
                    self.state = State::Count;
                }
                OverStep::Progress(OverProgress::Counting)
            }
        }
    }

    fn step_terminal(&mut self, s: &mut Session, host: TurnHost) -> OverStep {
        let outcome = s.terminal_turn(&self.core.guard, host, Op::ImportDrop { import: self.core.id });
        match outcome {
            TurnOutcome::Landed => {
                self.counts.turns = self.counts.turns.saturating_add(1);
                self.ended(End::Complete, StatusWritten::Written)
            }
            TurnOutcome::Wait(w) => {
                self.state = State::Terminal;
                OverStep::Waits(w)
            }
            // (no status: the record is already gone from memory, and one saved over it would be a record of nothing)
            TurnOutcome::NotDurable(kind) => self.close(s, Core::fail_without_status(kind)),
            other => self.after_other(s, host, other),
        }
    }
}

/// The `ImportChunk` of a start over's turn: no rows, no before-images, no exceptions; the cursor.
fn chunk_op(import: ImportId, cursor: Cursor) -> Op {
    Op::ImportChunk {
        chunk: Box::new(ImportChunk {
            import,
            begin: None,
            kind: ImportKind::StartOver,
            cursor,
            rows: ChunkRows::default(),
            before: BeforeChunk::default(),
            exceptions: ExceptionChunk::default(),
        }),
    }
}
