//! Preparing an import as a stream (I/O spec §5.6, PR 4): the files of every source are read ahead
//! through the process's I/O pool, per volume, while planning takes them in source order, exactly
//! as batch by batch ([`ImportJob::prepare_files`]) would; copies and moves run through the pool as
//! they are planned, so several cards (or drives) feed one destination at once. Batches are handed
//! over in order, each once its last copy has its outcome.
//!
//! What keeps the results those of one batch after another:
//! - planning (duplicates, sidecars, names, the rename sequence, folders) is the same code, run in
//!   file order ([`ImportJob::sort_file`], [`ImportJob::plan_file`]);
//! - a file with the content of a copy still under way waits, in planning, for that copy's outcome
//!   (it is a duplicate only if the copy is ready); so does a browsed record joining the library;
//! - a copy whose name family (`IMG.JPG`, `IMG.NEF`, `IMG-1.JPG`…) has one under way into the same
//!   folder starts after it (names are chosen when copying);
//! - a batch's items keep their places, whatever order its copies end in.
//!
//! Bounds: a volume has at most [`Lookahead::per_volume`] files read ahead and not yet done with
//! (planned without a copy, or copied), so a copy's read of its source still finds it in memory,
//! plus two for every reader the pool's controller has added to the volume above its start
//! (§5.7: so a volume whose limit climbs isn't taken as out of work);
//! planning stays within [`Lookahead::batches`] batches of the oldest batch not handed over.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use lcc_catalog::PhotoId;
use lcc_catalog::folders::VolumeKey;

use super::{
    How, ImportJob, Next, Planned, Prepared, PreparedItem, Sorted, Transfer, companion_plan, import_stems, probe_outcome, transfer_ok,
    transfer_outcome, workers,
};
use crate::io_sched::pool::Stream;
use crate::io_sched::{IoContext, JobOutcome};
use crate::media::ProbeInfo;

/// Batches planned ahead of the oldest one not yet handed over (its copies still under way).
pub(crate) const AHEAD_BATCHES: usize = 64;

/// How long a wait for a result blocks on one of the two streams before looking at the other.
const SLICE: Duration = Duration::from_millis(50);

/// How far preparing runs ahead.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Lookahead {
    /// Files per batch (each batch is handed over, and committed, as one).
    pub(crate) batch: usize,
    /// Files per volume read ahead and not yet done with: never fewer than a batch.
    pub(crate) per_volume: usize,
    /// Batches staged and planned ahead of the oldest one not handed over yet.
    pub(crate) batches: usize,
}

impl Lookahead {
    /// Today's batches ([`super::batch_size`]), two of them read ahead per volume (§5.6).
    pub(crate) fn new() -> Lookahead {
        let batch = super::batch_size();
        Lookahead { batch, per_volume: batch.saturating_mul(2), batches: AHEAD_BATCHES }
    }

    fn checked(self) -> Lookahead {
        let batch = self.batch.max(1);
        // (fewer than a batch could leave a batch waiting for its own files' reads)
        Lookahead { batch, per_volume: self.per_volume.max(batch), batches: self.batches.max(1) }
    }
}

type ProbeResult = Result<ProbeInfo, String>;

/// A read as planning takes it: a failure keeps whether its volume stopped responding.
type Probed = Result<ProbeInfo, super::ProbeError>;

/// A file read ahead (or to be): where it stands.
enum Read {
    /// Waiting for its volume's turn.
    Queued,
    /// Submitted: the stream index.
    Fed(usize),
    Arrived(Box<Probed>),
    /// Planning has its result.
    Taken,
    /// Planning passed it without needing it (a result still to come is dropped).
    Dropped,
}

struct Pos {
    path: String,
    vol: usize,
    read: Read,
    /// Holds a place in its volume's look-ahead.
    holds: bool,
}

struct VolFeed {
    key: VolumeKey,
    /// Positions waiting to be read, in file order (entries no longer queued are skipped).
    queue: VecDeque<usize>,
    /// Places held ([`Pos::holds`]).
    held: usize,
}

/// A batch staged: its files after the `beforeImport` hook, from position `first` on.
struct Staged {
    first: usize,
    files: Vec<String>,
    out: Prepared,
}

enum Slot {
    Item(PreparedItem),
    /// A transfer's outcome, by transfer id.
    Transfer(usize),
}

/// A batch planned, waiting for its transfers' outcomes before it is handed over.
struct Planning {
    out: Prepared,
    slots: Vec<Slot>,
    /// Slots before this one have their outcomes ([`Run::complete`] goes on from here: an
    /// outcome, once in, stays until the batch is assembled).
    ready: usize,
}

impl Planning {
    fn new(out: Prepared, slots: Vec<Slot>) -> Planning {
        Planning { out, slots, ready: 0 }
    }
}

struct Pending {
    hash: Option<String>,
    family: (String, String),
    pos: Option<usize>,
    path: String,
    dir: std::path::PathBuf,
    moving: bool,
}

/// Why preparing stopped early.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Cancel,
    /// Nobody takes the batches any more.
    Refused,
}

/// What a wait is for: the stream to block on when nothing has come.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wait {
    Probes,
    Transfers,
}

type Emit<'e> = &'e mut dyn FnMut(Prepared) -> bool;

struct Run<'a> {
    ctx: &'a Arc<IoContext>,
    look: Lookahead,
    /// The caller's cancel flag, linked to both streams: the pool starts no read or copy once it
    /// is set, before this run next looks.
    cancel: &'a Arc<AtomicBool>,
    files: Vec<String>,
    /// Batches staged so far (the next chunk of `files` to stage).
    staged_chunks: usize,
    next_pos: usize,
    staged: VecDeque<Staged>,
    /// Planned batches not yet handed over, oldest first.
    planned: VecDeque<Planning>,
    /// Batches handed over.
    emitted: usize,
    probes: Option<Stream<ProbeResult>>,
    /// The mount list both streams key paths with, read once, when the first one opens.
    mounts: Option<Arc<lcc_catalog::folders::Mounts>>,
    pos: HashMap<usize, Pos>,
    vols: Vec<VolFeed>,
    probe_index: HashMap<usize, usize>,
    /// Probes a preceding scan left, by position, for the read that checks them ([`Run::need`]).
    cached: HashMap<usize, ProbeInfo>,
    transfers: Option<Stream<PreparedItem>>,
    next_tid: usize,
    transfer_index: HashMap<usize, usize>,
    pending: HashMap<usize, Pending>,
    outcomes: HashMap<usize, Option<PreparedItem>>,
    /// Transfers waiting for an earlier one of their family, per family.
    held: HashMap<(String, String), VecDeque<(usize, Box<Transfer>)>>,
    /// Pending transfers (under way or held) per family and per content hash.
    families: HashMap<(String, String), usize>,
    hashes: HashMap<String, usize>,
    stop: Option<Stop>,
    /// Copy as DNG's reader of the copied file (the session's).
    file_bytes: Option<crate::merge::ByteReader>,
    /// The run's reads as one diagnostics step, opened at the first read ([`Reads`]).
    reads: Option<Reads>,
}

/// Diagnostics (issue #1363): a run's file reads recorded as [`super::probe_all`] records a call's,
/// one `probe_all` step (in the in-flight file while it runs) with `files`, the reads submitted,
/// and `done`, the reads that returned, and a `probe_file` leaf per read. A probe a preceding scan
/// left that still holds is no read and is counted in neither. The step ends `failed` when a read
/// was refused, panicked or met a volume that stopped responding, `cancelled` when a cancel left
/// reads unreturned, else `ok` (reads ahead that planning no longer needed may still be under way:
/// they are not waited for, as the run doesn't wait for them).
struct Reads {
    span: lcc_diag::Span<'static>,
    /// The import's probe with each read timed as a `probe_file` leaf and counted in `done`.
    probe: crate::media::FileProbe,
    files: u64,
    done: Arc<std::sync::atomic::AtomicUsize>,
    failed: bool,
}

impl Reads {
    fn open(probe: crate::media::FileProbe) -> Reads {
        let span = lcc_diag::span_at(lcc_diag::Level::Normal, lcc_diag::Subsystem::Probe, "probe_all", lcc_diag::Class::Top, &[]);
        let done = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = done.clone();
        let probe: crate::media::FileProbe = Arc::new(move |p: &str| {
            let leaf = lcc_diag::span(lcc_diag::Subsystem::Probe, "probe_file", lcc_diag::Class::Leaf, &[]);
            let r = probe(p);
            leaf.done(&r);
            counted.fetch_add(1, Relaxed);
            r
        });
        Reads { span, probe, files: 0, done, failed: false }
    }

    fn done(&self) -> u64 {
        self.done.load(Relaxed) as u64
    }

    fn end(self, cancelled: bool) {
        let done = self.done();
        let mut span = self.span;
        span.set("files", lcc_diag::Val::U64(self.files));
        span.set("done", lcc_diag::Val::U64(done));
        span.finish(if self.failed {
            lcc_diag::Outcome::Failed
        } else if cancelled && done < self.files {
            lcc_diag::Outcome::Cancelled
        } else {
            lcc_diag::Outcome::Ok
        });
    }
}

impl ImportJob {
    /// [`ImportJob::prepare_files`] over every file of an import, batch by batch, handing each
    /// batch to `emit` in file order (`false`: nobody takes them any more; what is not yet handed
    /// over is taken back, [`Prepared::rollback`]; so is it after a panic in planning). The
    /// batches and their items are what one
    /// [`ImportJob::prepare_files`] call per [`super::batch_size`] files would give; the reads and
    /// copies of several volumes run at once meanwhile (I/O spec §5.6). Stops before the next file
    /// once `cancel` is set: the batches with items are still handed over (the last ones cut short).
    pub fn prepare_stream(&mut self, files: Vec<String>, cancel: &Arc<AtomicBool>, mut emit: impl FnMut(Prepared) -> bool) {
        self.prepare_streamed(IoContext::global(), files, cancel, Lookahead::new(), &mut emit);
    }

    /// The stream as one batch of every file: what one [`ImportJob::prepare_files`] call gives (the
    /// same planning, the same items), its reads all made first as that call makes them, its copies
    /// run as they are planned (one after another only where a name family or a content needs it)
    /// instead of in flushes. A cancel before it begins gives an empty batch.
    pub(crate) fn prepare_whole(&mut self, ctx: &Arc<IoContext>, files: Vec<String>, cancel: &Arc<AtomicBool>) -> Prepared {
        let n = files.len().max(1);
        let look = Lookahead { batch: n, per_volume: n, batches: 1 };
        let mut out = None;
        self.prepare_streamed(ctx, files, cancel, look, &mut |p| {
            out = Some(p);
            true
        });
        out.unwrap_or_default()
    }

    /// [`ImportJob::prepare_streamed_once`], then the files whose replacements (a plug-in's
    /// `beforeImport` hook gave them) failed to import, prepared as they are
    /// ([`Prepared::take_failed_replacements`]).
    pub(crate) fn prepare_streamed(&mut self, ctx: &Arc<IoContext>, files: Vec<String>, cancel: &Arc<AtomicBool>, look: Lookahead, emit: Emit<'_>) {
        self.note_found_files(&files);
        let mut fell = Vec::new();
        let mut refused = false;
        self.prepare_streamed_once(ctx, files, cancel, look, &mut |mut p| {
            fell.extend(p.take_failed_replacements());
            let taken = emit(p);
            refused |= !taken;
            taken
        });
        if fell.is_empty() || refused || cancel.load(Relaxed) {
            return;
        }
        // (the companion JPEG a failed replacement claimed goes back to its original)
        self.fell_back(&fell);
        let retry = fell.iter().map(|f| f.original.clone()).collect();
        // each batch of the files prepared again knows why (the report and `afterImport` say so)
        self.without_hooks(|j| {
            j.prepare_streamed_once(ctx, retry, cancel, look, &mut |mut p| {
                p.fell_back.clone_from(&fell);
                emit(p)
            })
        });
    }

    fn prepare_streamed_once(&mut self, ctx: &Arc<IoContext>, files: Vec<String>, cancel: &Arc<AtomicBool>, look: Lookahead, emit: Emit<'_>) {
        if files.is_empty() {
            return;
        }
        // the library as it was, for the first batch's stem sidecars (as prepare_files gives it)
        let mut library = self.look_up_library();
        // the companion pairing (issue #1692) is the whole import's: computed once over every
        // file, so a JPEG and its raw in different batches still come out as one photo
        if !self.companion_planned {
            self.companion_plan = if self.companions { companion_plan(library.as_ref(), &files, &self.originals) } else { Default::default() };
            self.companion_planned = true;
        }
        let mut run = Run::new(ctx, look.checked(), cancel, files, self.file_bytes.clone());
        let chunks = run.files.len().div_ceil(run.look.batch);
        for k in 0..chunks {
            // within the horizon: the oldest batch not handed over is at most `batches` behind
            while run.stop.is_none() && k >= run.emitted.saturating_add(run.look.batches) {
                run.pump(self, Some(Wait::Transfers), emit);
            }
            // (as one call per batch: a cancel before a batch begins leaves it out)
            if run.stop.is_none() && cancel.load(Relaxed) {
                run.halt(Stop::Cancel);
            }
            if run.stop.is_some() {
                break;
            }
            // (this batch, if not staged ahead yet; the ones after it are staged as results come)
            run.stage(self, k.saturating_add(1));
            let Some(batch) = run.staged.pop_front() else { break };
            let planning = self.plan_streamed(&mut run, batch, library.take(), emit);
            run.planned.push_back(planning);
            if run.stop.is_some() {
                break;
            }
        }
        run.finish(self, emit);
    }

    /// Plan one staged batch in file order (as [`ImportJob::prepare_files`] does), its transfers
    /// submitted as they are planned. Stops early (the batch cut short) when the run stops.
    fn plan_streamed(&mut self, run: &mut Run<'_>, batch: Staged, library: Option<lcc_catalog::Catalog>, emit: Emit<'_>) -> Planning {
        let Staged { first, files, mut out } = batch;
        let mut todo: Vec<(usize, String)> = Vec::new();
        let mut follow: HashMap<String, PhotoId> = HashMap::new();
        for (i, f) in files.into_iter().enumerate() {
            let pos = first.saturating_add(i);
            // a browsed record joining the library is a duplicate of a copy ready before it
            if let Some(h) = self.promote_hash(&f).map(str::to_string)
                && !run.wait_hash(self, &h, emit)
            {
                out.cut_short = true;
                return Planning::new(out, Vec::new());
            }
            match self.sort_file(f, &mut follow) {
                Sorted::Item(it) => {
                    out.items.push(it);
                    run.release(pos);
                }
                Sorted::Todo(f) => todo.push((pos, f)),
            }
        }
        let paths: Vec<String> = todo.iter().map(|(_, f)| f.clone()).collect();
        // a probe a preceding scan left is checked against its file's disk by the file's own job
        // (on its volume, never here: a hung source can't hold planning, and cancel returns)
        let mut cached = self.take_cached(&paths);
        for (pos, path) in &todo {
            if let Some(info) = cached.remove(path) {
                run.cached.insert(*pos, info);
            }
            run.need(self, *pos, path);
        }
        let mut slots = Vec::new();
        // every read of the batch, before its first file is planned (the stem sidecars' owners);
        // `arrived`: the reads before it have come (a read, once in, stays until taken below)
        let mut arrived = 0;
        while run.stop.is_none() {
            while todo.get(arrived).is_some_and(|(pos, _)| run.arrived(*pos)) {
                arrived += 1;
            }
            if arrived >= todo.len() {
                break;
            }
            run.pump(self, Some(Wait::Probes), emit);
        }
        if run.stop.is_some() {
            out.cut_short = !todo.is_empty();
            out.rename_next = self.rename_next();
            return Planning::new(out, slots);
        }
        let probed: Vec<Probed> = todo.iter().map(|(pos, _)| run.take(*pos)).collect();
        crate::memory::release();
        // (each replacement as the file it stands for: its sidecars are beside that one)
        let stems = import_stems(library.as_ref(), &self.found_all(&paths), &probed);
        let mut listing = crate::sidecar::FolderListing::default();
        for ((pos, path), info) in todo.into_iter().zip(probed) {
            run.pump(self, None, emit);
            if run.stop.is_some() {
                out.cut_short = true;
                break;
            }
            // a JPEG beside its raw (companions on, issue #1692): not a photo of its own; the raw
            // already in the library is pointed at it. Not one: a file the library has a photo at
            // (a duplicate here), or one with a Local record ([`ImportJob::companion_plan`])
            if !self.by_path.contains_key(&path)
                && !self.following.contains(&path)
                && let Some(raw) = self.companion_plan.get(&path).cloned()
            {
                out.items.push(PreparedItem::Companion { path, raw });
                run.release(pos);
                continue;
            }
            let info = match info {
                Ok(i) => i,
                Err(e) => {
                    slots.push(Slot::Item(self.probe_failed(path, e)));
                    run.release(pos);
                    continue;
                }
            };
            let promote = follow.get(&path).copied();
            // a copy of a file whose transfer is still pending: a duplicate only if that one succeeds
            if !self.opts.local
                && let Some(h) = info.content_hash.clone()
                && !run.wait_hash(self, &h, emit)
            {
                out.cut_short = true;
                break;
            }
            let Planned { kept, next } = self.plan_file(path, info, promote, &stems, &mut listing, run.cancel);
            slots.extend(kept.map(Slot::Item));
            match next {
                Next::Transfer(t) => slots.push(Slot::Transfer(run.add_transfer(t, pos))),
                Next::Item(it) => {
                    slots.push(Slot::Item(it));
                    run.release(pos);
                }
            }
        }
        out.rename_next = self.rename_next();
        Planning::new(out, slots)
    }
}

impl<'a> Run<'a> {
    fn new(
        ctx: &'a Arc<IoContext>,
        look: Lookahead,
        cancel: &'a Arc<AtomicBool>,
        files: Vec<String>,
        file_bytes: Option<crate::merge::ByteReader>,
    ) -> Run<'a> {
        Run {
            ctx,
            look,
            cancel,
            files,
            staged_chunks: 0,
            next_pos: 0,
            staged: VecDeque::new(),
            planned: VecDeque::new(),
            emitted: 0,
            probes: None,
            mounts: None,
            pos: HashMap::new(),
            vols: Vec::new(),
            probe_index: HashMap::new(),
            cached: HashMap::new(),
            transfers: None,
            next_tid: 0,
            transfer_index: HashMap::new(),
            pending: HashMap::new(),
            outcomes: HashMap::new(),
            held: HashMap::new(),
            families: HashMap::new(),
            hashes: HashMap::new(),
            stop: None,
            file_bytes,
            reads: None,
        }
    }

    /// Stage the chunks before `upto`, each one's reads fed as soon as it is staged.
    fn stage(&mut self, job: &mut ImportJob, upto: usize) {
        while self.staged_chunks < upto && self.stage_one(job) {}
    }

    /// One more chunk staged ahead, within [`Lookahead::batches`] of the oldest batch not handed
    /// over, unless the run stopped. Staging asks the `beforeImport` hook about each file (a call
    /// to the file's volume and to the plug-in), so it runs a batch at a time between results
    /// ([`Run::pump`]): the first reads and the first batch never wait for the hook to see the
    /// whole horizon, and a cancel is noticed between batches.
    fn stage_ahead(&mut self, job: &mut ImportJob) -> bool {
        self.stop.is_none() && self.staged_chunks < self.emitted.saturating_add(self.look.batches) && self.stage_one(job)
    }

    /// Stage the next chunk (the `beforeImport` hook; which of its files may be read ahead) and
    /// feed the reads; `false` when every chunk is staged.
    fn stage_one(&mut self, job: &mut ImportJob) -> bool {
        let start = self.staged_chunks.saturating_mul(self.look.batch);
        let Some(chunk) = self.files.get(start..).map(|rest| rest.iter().take(self.look.batch).cloned().collect::<Vec<_>>()) else {
            return false;
        };
        if chunk.is_empty() {
            return false;
        }
        self.staged_chunks += 1;
        let (files, out) = job.filter_batch(chunk, self.cancel);
        let first = self.next_pos;
        self.next_pos = self.next_pos.saturating_add(files.len());
        if job.probe.is_some() {
            for (i, f) in files.iter().enumerate() {
                if job.may_read(f) {
                    self.queue(first.saturating_add(i), f);
                }
            }
        }
        self.staged.push_back(Staged { first, files, out });
        self.feed(job);
        true
    }

    /// The import's mount list (§5.1: read once, waiting up to about a second, for both streams).
    fn mounts(&mut self) -> Arc<lcc_catalog::folders::Mounts> {
        let ctx = self.ctx;
        self.mounts.get_or_insert_with(|| ctx.mounts.fresh(ctx.shared.clock.as_ref(), ctx.mount_wait)).clone()
    }

    fn probe_stream(&mut self) -> &mut Stream<ProbeResult> {
        let (ctx, cancel, mounts) = (self.ctx, self.cancel, self.mounts());
        self.probes.get_or_insert_with(|| super::probe_stream(ctx, Some(mounts), cancel))
    }

    fn vol_of(&mut self, path: &str) -> usize {
        let key = self.probe_stream().volume_of(path);
        match self.vols.iter().position(|v| v.key == key) {
            Some(i) => i,
            None => {
                self.vols.push(VolFeed { key, queue: VecDeque::new(), held: 0 });
                self.vols.len() - 1
            }
        }
    }

    /// Queue position `p` (file `path`) to be read ahead on its volume.
    fn queue(&mut self, p: usize, path: &str) {
        let vol = self.vol_of(path);
        if let Some(v) = self.vols.get_mut(vol) {
            v.queue.push_back(p);
        }
        self.pos.insert(p, Pos { path: path.to_string(), vol, read: Read::Queued, holds: false });
    }

    /// Read ahead what each volume has room for, in file order, every volume's reads in one submit
    /// (so the pool sees every volume's work at once and shares its slots between them, rather than
    /// giving the first volume submitted every slot).
    fn feed(&mut self, job: &ImportJob) {
        if self.stop.is_some() {
            return;
        }
        let mut picks = Vec::new();
        for v in 0..self.vols.len() {
            // (two more places for every reader the pool's controller added to the volume, so
            // a volume whose limit climbs keeps work queued and isn't taken as out of work)
            let room = self.vols.get(v).map_or(0, |vf| self.ctx.shared.raised(&vf.key)).saturating_mul(2).saturating_add(self.look.per_volume);
            while let Some(vf) = self.vols.get_mut(v)
                && vf.held < room
                && let Some(p) = vf.queue.pop_front()
            {
                if let Some(e) = self.pos.get_mut(&p).filter(|e| matches!(e.read, Read::Queued)) {
                    e.holds = true;
                    vf.held = vf.held.saturating_add(1);
                    picks.push(p);
                }
            }
        }
        self.submit_probes(job, picks);
    }

    /// Read positions `ps` (their places already held).
    fn submit_probes(&mut self, job: &ImportJob, ps: Vec<usize>) {
        let Some(probe) = job.probe.clone() else { return };
        let probe = self.reads.get_or_insert_with(|| Reads::open(probe)).probe.clone();
        let mut jobs = Vec::with_capacity(ps.len());
        let mut reads = 0u64;
        for p in &ps {
            let Some(path) = self.pos.get(p).map(|e| e.path.clone()) else { continue };
            let cached = self.cached.remove(p);
            reads += u64::from(cached.is_none());
            jobs.push(super::probe_job(&probe, &path, cached));
        }
        if jobs.is_empty() {
            return;
        }
        job.read_total.fetch_add(jobs.len(), Relaxed);
        let submitted = self.probe_stream().submit(jobs);
        if let Some(r) = self.reads.as_mut() {
            r.files = r.files.saturating_add(reads);
            r.failed |= submitted.is_err();
        }
        for (k, p) in ps.into_iter().enumerate() {
            let Some(e) = self.pos.get_mut(&p) else { continue };
            match &submitted {
                Ok(r) => {
                    let index = r.start.saturating_add(k);
                    e.read = Read::Fed(index);
                    self.probe_index.insert(index, p);
                }
                Err(err) => e.read = Read::Arrived(Box::new(Err(super::refused_probe(&e.path, *err)))),
            }
        }
    }

    /// Planning needs position `p`'s read (`path`): queued ones wait for their volume's turn, one
    /// not read ahead (planning's own guess was wrong) is read now.
    fn need(&mut self, job: &ImportJob, p: usize, path: &str) {
        if job.probe.is_none() {
            // (no file access: a cached probe is used as it is, as `probe_all_cached` does)
            let info = self.cached.remove(&p).unwrap_or_else(|| super::unread_info(path));
            self.pos.insert(p, Pos { path: path.to_string(), vol: usize::MAX, read: Read::Arrived(Box::new(Ok(info))), holds: false });
            return;
        }
        if self.pos.contains_key(&p) {
            return;
        }
        let vol = self.vol_of(path);
        if let Some(vf) = self.vols.get_mut(vol) {
            vf.held = vf.held.saturating_add(1);
        }
        self.pos.insert(p, Pos { path: path.to_string(), vol, read: Read::Queued, holds: true });
        if self.stop.is_none() {
            self.submit_probes(job, vec![p]);
        } else {
            self.pos
                .insert(p, Pos { path: path.to_string(), vol, read: Read::Arrived(Box::new(Err(String::from("not probed").into()))), holds: false });
            if let Some(vf) = self.vols.get_mut(vol) {
                vf.held = vf.held.saturating_sub(1);
            }
        }
    }

    fn arrived(&self, p: usize) -> bool {
        self.pos.get(&p).is_some_and(|e| matches!(e.read, Read::Arrived(_)))
    }

    fn take(&mut self, p: usize) -> Probed {
        match self.pos.get_mut(&p) {
            Some(e) => match std::mem::replace(&mut e.read, Read::Taken) {
                Read::Arrived(r) => *r,
                _ => Err(String::from("not probed").into()),
            },
            None => Err(String::from("not probed").into()),
        }
    }

    /// Planning is done with position `p` (or a transfer of it has its outcome): its volume's
    /// place is free.
    fn release(&mut self, p: usize) {
        let Some(e) = self.pos.get_mut(&p) else { return };
        if e.holds {
            e.holds = false;
            if let Some(vf) = self.vols.get_mut(e.vol) {
                vf.held = vf.held.saturating_sub(1);
            }
        }
        if matches!(e.read, Read::Fed(_)) {
            e.read = Read::Dropped;
        } else {
            self.pos.remove(&p);
        }
    }

    /// A transfer planned at position `p`: under way at once, or after the pending one of its
    /// name family. Its id.
    fn add_transfer(&mut self, t: Box<Transfer>, p: usize) -> usize {
        let tid = self.next_tid;
        self.next_tid = self.next_tid.saturating_add(1);
        let hash = t.info.content_hash.clone();
        if let Some(h) = &hash {
            *self.hashes.entry(h.clone()).or_default() += 1;
        }
        let family = t.family.clone();
        let moving = matches!(t.how, How::Place { .. });
        self.pending.insert(tid, Pending { hash, family: family.clone(), pos: Some(p), path: t.path.clone(), dir: t.dir.clone(), moving });
        let busy = self.families.entry(family.clone()).or_default();
        *busy += 1;
        if *busy > 1 {
            self.held.entry(family).or_default().push_back((tid, t));
        } else {
            self.submit_transfer(tid, t);
        }
        tid
    }

    fn submit_transfer(&mut self, tid: usize, t: Box<Transfer>) {
        let ctx = self.ctx;
        // (what its outcome needs is pending already)
        let (job, _) = super::transfer_job(*t, self.file_bytes.clone());
        let (cancel, mounts) = (self.cancel, self.mounts());
        let stream =
            self.transfers.get_or_insert_with(|| Stream::with_mounts(ctx, workers(usize::MAX), transfer_ok, mounts).with_cancel(cancel.clone()));
        match stream.submit(vec![job]) {
            Ok(r) => {
                self.transfer_index.insert(r.start, tid);
            }
            Err(e) => {
                let path = self.pending.get(&tid).map(|p| p.path.clone()).unwrap_or_default();
                self.resolved(tid, Some(super::refused_transfer(path, e)));
            }
        }
    }

    /// Transfer `tid` has its outcome (`None`: not started): the next of its family may start.
    fn resolved(&mut self, tid: usize, item: Option<PreparedItem>) {
        self.outcomes.insert(tid, item);
        let Some(p) = self.pending.remove(&tid) else { return };
        if let Some(h) = &p.hash
            && let Some(n) = self.hashes.get_mut(h)
        {
            *n = n.saturating_sub(1);
            if *n == 0 {
                self.hashes.remove(h);
            }
        }
        if let Some(n) = self.families.get_mut(&p.family) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                self.families.remove(&p.family);
            }
        }
        if let Some(pos) = p.pos {
            self.release(pos);
        }
        let next = self.held.get_mut(&p.family).and_then(VecDeque::pop_front);
        if let Some((t2, t)) = next {
            if self.stop.is_some() {
                // (stopping: it never starts)
                self.resolved(t2, None);
            } else {
                self.submit_transfer(t2, t);
            }
        }
    }

    /// Wait until no transfer with content `h` is pending; `false` if the run stopped first.
    fn wait_hash(&mut self, job: &mut ImportJob, h: &str, emit: Emit<'_>) -> bool {
        while self.stop.is_none() && self.hashes.contains_key(h) {
            self.pump(job, Some(Wait::Transfers), emit);
        }
        self.stop.is_none()
    }

    fn on_probe(&mut self, job: &ImportJob, index: usize, outcome: JobOutcome<ProbeResult>) {
        if outcome.counts_as_done() {
            job.read_done.fetch_add(1, Relaxed);
        }
        if let Some(r) = self.reads.as_mut() {
            r.failed |= matches!(outcome, JobOutcome::VolumeNotResponding { .. } | JobOutcome::Panicked(_));
            r.span.note("done", lcc_diag::Val::U64(r.done()));
        }
        let Some(p) = self.probe_index.remove(&index) else { return };
        let Some(e) = self.pos.get_mut(&p) else { return };
        match e.read {
            Read::Fed(i) if i == index => e.read = Read::Arrived(Box::new(probe_outcome(outcome, &e.path, "not probed"))),
            Read::Dropped => {
                self.pos.remove(&p);
            }
            _ => {}
        }
    }

    /// A transfer's outcome; `job` counts it and notes a ready copy's content (none: the run is
    /// being taken back, [`Run::drop`]).
    fn on_transfer(&mut self, job: Option<&mut ImportJob>, index: usize, outcome: JobOutcome<PreparedItem>) {
        let Some(tid) = self.transfer_index.remove(&index) else { return };
        let counts = outcome.counts_as_done();
        let item = match self.pending.get(&tid) {
            Some(p) => transfer_outcome(outcome, p.path.clone(), &p.dir, p.moving),
            None => None,
        };
        if let Some(job) = job {
            if counts {
                job.done.fetch_add(1, Relaxed);
            }
            if let Some(it) = &item {
                job.note_transfer(it);
            }
        }
        self.resolved(tid, item);
    }

    /// Take every result that has come, stage one more batch ahead ([`Run::stage_ahead`]), read
    /// ahead, hand over the batches that are complete; with `wait`, block a little on that stream
    /// first when nothing has come and nothing was staged. Notices cancel.
    fn pump(&mut self, job: &mut ImportJob, wait: Option<Wait>, emit: Emit<'_>) {
        if self.stop.is_none() && self.cancel.load(Relaxed) {
            self.halt(Stop::Cancel);
        }
        let got = self.drain(job);
        // a batch more staged ahead, instead of blocking when nothing has come
        let staged = self.stage_ahead(job);
        if !got
            && !staged
            && let Some(w) = wait
        {
            match w {
                Wait::Probes if self.probes.is_some() => self.drain_probes(job, SLICE),
                Wait::Transfers if self.transfers.is_some() => self.drain_transfers(Some(job), SLICE),
                // (nothing can come on a stream never opened: look at the other one)
                Wait::Probes => self.drain_transfers(Some(job), SLICE),
                Wait::Transfers => self.drain_probes(job, SLICE),
            };
        }
        self.feed(job);
        if self.stop.is_none() {
            self.emit_ready(emit);
        }
    }

    fn drain(&mut self, job: &mut ImportJob) -> bool {
        let a = self.drain_probes(job, Duration::ZERO);
        let b = self.drain_transfers(Some(job), Duration::ZERO);
        a || b
    }

    /// Take the probe results that have come (waiting up to `wait` for the first).
    fn drain_probes(&mut self, job: &ImportJob, wait: Duration) -> bool {
        let mut got = false;
        let mut w = wait;
        while let Some(s) = self.probes.as_mut() {
            let Some((i, o, _)) = s.recv_timeout(w) else { break };
            self.on_probe(job, i, o);
            got = true;
            w = Duration::ZERO;
        }
        got
    }

    fn drain_transfers(&mut self, mut job: Option<&mut ImportJob>, wait: Duration) -> bool {
        let mut got = false;
        let mut w = wait;
        while let Some(s) = self.transfers.as_mut() {
            let Some((i, o, _)) = s.recv_timeout(w) else { break };
            self.on_transfer(job.as_deref_mut(), i, o);
            got = true;
            w = Duration::ZERO;
        }
        got
    }

    /// Hand over the oldest batches whose transfers all have outcomes.
    fn emit_ready(&mut self, emit: Emit<'_>) {
        while let Some(front) = self.planned.front_mut()
            && Run::complete(front, &self.outcomes)
        {
            let Some(b) = self.planned.pop_front() else { break };
            let out = self.assemble(b);
            self.emitted = self.emitted.saturating_add(1);
            if !emit(out) {
                self.halt(Stop::Refused);
                return;
            }
        }
    }

    /// Whether every transfer of batch `b` has its outcome, looking on from the last slot seen
    /// without one (so a batch of n files is checked in O(n) over all its calls, not per call).
    fn complete(b: &mut Planning, outcomes: &HashMap<usize, Option<PreparedItem>>) -> bool {
        while let Some(s) = b.slots.get(b.ready) {
            if let Slot::Transfer(t) = s
                && !outcomes.contains_key(t)
            {
                return false;
            }
            b.ready += 1;
        }
        true
    }

    /// A planned batch's items in file order (a transfer not started leaves its batch cut short).
    fn assemble(&mut self, b: Planning) -> Prepared {
        let Planning { mut out, slots, .. } = b;
        for s in slots {
            match s {
                Slot::Item(it) => out.items.push(it),
                Slot::Transfer(t) => match self.outcomes.remove(&t).flatten() {
                    Some(it) => out.items.push(it),
                    None => out.cut_short = true,
                },
            }
        }
        out
    }

    fn halt(&mut self, why: Stop) {
        if self.stop.is_some() {
            return;
        }
        self.stop = Some(why);
        if let Some(s) = self.probes.as_mut() {
            s.cancel();
        }
        if let Some(s) = self.transfers.as_mut() {
            s.cancel();
        }
    }

    /// Transfers still held behind an earlier one of their family never start.
    fn drop_held(&mut self) {
        let held: Vec<usize> = self.held.drain().flat_map(|(_, q)| q.into_iter().map(|(t, _)| t)).collect();
        for t in held {
            self.resolved(t, None);
        }
    }

    /// Whether every transfer has its outcome; else wait a little for the next ones. A stopped
    /// run whose pool stopped too (a supervisor panic) leaves the copies still running behind, as
    /// a cancel leaves them (outcome unknown): no rule watches them any more.
    fn transfers_done(&mut self, mut job: Option<&mut ImportJob>) -> bool {
        if self.transfer_index.is_empty() {
            // (nothing more can come: a transfer still held has no earlier one under way)
            if self.held.is_empty() {
                return true;
            }
            self.drop_held();
            return false;
        }
        if !self.drain_transfers(job.as_deref_mut(), SLICE) && self.transfers.as_ref().is_some_and(Stream::left_behind) {
            let left: Vec<usize> = self.transfer_index.keys().copied().collect();
            for index in left {
                self.on_transfer(job.as_deref_mut(), index, JobOutcome::Cancelled);
            }
        }
        false
    }

    /// Wait for every transfer's outcome (and every read under way), then hand over what remains,
    /// in order; after a refusal, take it back instead.
    fn finish(&mut self, job: &mut ImportJob, emit: Emit<'_>) {
        if self.stop.is_some() {
            self.drop_held();
        }
        // (reads ahead that nobody needs any more are not waited for: the stream, dropped, cancels
        // them, and the pool sees to the ones under way)
        loop {
            if self.stop.is_none() && self.cancel.load(Relaxed) {
                self.halt(Stop::Cancel);
                self.drop_held();
            }
            if self.stop.is_none() {
                self.emit_ready(emit);
            }
            self.drain_probes(job, Duration::ZERO);
            if self.transfers_done(Some(job)) {
                break;
            }
        }
        // stopped: what is planned goes over as it stands (cut short), or is taken back
        while let Some(b) = self.planned.pop_front() {
            let out = self.assemble(b);
            if self.stop == Some(Stop::Refused) {
                out.rollback();
                continue;
            }
            if !emit(out) {
                self.stop = Some(Stop::Refused);
            }
        }
        self.probes = None;
        if let Some(s) = self.transfers.as_mut() {
            s.close();
        }
        if let Some(r) = self.reads.take() {
            r.end(self.stop == Some(Stop::Cancel) || self.cancel.load(Relaxed));
        }
    }
}

impl Drop for Run<'_> {
    /// A run left before [`Run::finish`] handed everything over (a panic in planning, which the
    /// caller's guard logs) is taken back as a refused one is: the copies under way are waited
    /// for (no further one starts; a cancel's rules leave a hung one behind), then what the
    /// batches planned and not handed over placed is removed ([`Prepared::rollback`]: a Move's
    /// files), the batch being planned's copies included. After `finish` nothing is left.
    fn drop(&mut self) {
        if self.planned.is_empty() && self.transfer_index.is_empty() && self.outcomes.is_empty() {
            return;
        }
        self.halt(Stop::Refused);
        self.drop_held();
        while self.transfers.is_some() && !self.transfers_done(None) {}
        while let Some(b) = self.planned.pop_front() {
            self.assemble(b).rollback();
        }
        let rest = Prepared { items: self.outcomes.drain().filter_map(|(_, it)| it).collect(), ..Prepared::default() };
        rest.rollback();
    }
}
