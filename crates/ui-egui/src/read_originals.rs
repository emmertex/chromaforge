use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use lcc_catalog::PhotoId;
use lcc_engine::cmd::read_originals;

use crate::LccApp;
use crate::i18n::tr_format;

pub const LABEL: &str = lcc_brand::msgid("Reading originals");

pub const BATCH: usize = 500;

#[derive(Clone, Debug, Default)]
pub struct OriginalsState {
    library: Option<u64>,

    tried: HashSet<PhotoId>,

    /// `tried` holds the photos whose originals were away when last tried (issue #2236).
    seeded: bool,

    /// Sidecars this library's reading has found to disagree with the catalog so far: the grid alone doesn't say when.
    disagree: usize,

    idle: bool,
    running: bool,

    total: u64,

    run_start: usize,

    run: Option<ReaderRun>,

    #[cfg(test)]
    batch: Option<usize>,
}

#[cfg(test)]
impl OriginalsState {
    /// Whether the photos left out across launches were taken in, and the photos left to read are listed.
    pub(crate) fn settled(&self) -> bool {
        self.seeded && self.idle
    }

    pub(crate) fn tried(&self, id: PhotoId) -> bool {
        self.tried.contains(&id)
    }
}

#[derive(Clone, Debug)]
struct ReaderRun {
    reader: Arc<Mutex<read_originals::OriginalsReader>>,
    cancel: Arc<AtomicBool>,
}

fn batch_size(state: &OriginalsState) -> usize {
    #[cfg(test)]
    if let Some(n) = state.batch {
        return n;
    }
    let _ = state;
    BATCH
}

#[cfg(test)]
pub(crate) fn use_batches_of(app: &mut LccApp, n: usize) {
    app.ui.originals = OriginalsState { library: Some(app.session.library_generation()), batch: Some(n), ..OriginalsState::default() };
}

pub fn wake(app: &mut LccApp) {
    let state = &mut app.ui.originals;
    state.idle = false;
    if !state.running {
        state.total = 0;
    }
}

pub fn tick(app: &mut LccApp) {
    let library = app.session.library_generation();
    if app.ui.originals.library != Some(library) {
        app.ui.originals = OriginalsState { library: Some(library), ..OriginalsState::default() };
    }
    let state = &app.ui.originals;
    if state.running || state.idle {
        return;
    }
    // While an import of this library is not over its photos wait: a photo is read once, with what the whole import says of
    // it, and taking the import back would find each one read as changed since. (`library.readOriginals` refuses then.)
    if app.session.photos_wait_for_import() {
        return;
    }

    let Some(probe) = read_originals::file_probe(&app.session) else {
        app.ui.originals.idle = true;
        return;
    };
    // the photos whose originals were away when last tried are left out, across launches (issue #2236); the look at
    // whether they are back comes first, so those that are back are read
    if !state.seeded {
        let Some(left_out) = read_originals::left_out(&mut app.session) else { return };
        let state = &mut app.ui.originals;
        state.tried.extend(left_out);
        state.seeded = true;
    }
    let state = &app.ui.originals;

    let (batch, next) = read_originals::next_batch(&app.session.catalog, &state.tried, batch_size(state), usize::MAX);
    if batch.is_empty() {
        app.ui.originals.idle = true;
        app.ui.originals.total = 0;
        app.ui.originals.run = None;
        return;
    }
    let state = &mut app.ui.originals;
    if state.total == 0 {
        let unread = read_originals::count_unread(&app.session.catalog);
        let tried_unread = state.tried.iter().filter(|id| app.session.catalog.photo(**id).is_some_and(|p| read_originals::is_unread(p))).count();
        state.total = unread.saturating_sub(tried_unread).max(batch.len()) as u64;
        state.run_start = state.tried.len();
    }
    let total = state.total;
    let done_before = (state.tried.len().saturating_sub(state.run_start) as u64).min(total);
    state.tried.extend(batch.iter().map(|u| u.id));
    state.running = true;
    let ReaderRun { reader, cancel } = state
        .run
        .get_or_insert_with(|| ReaderRun {
            reader: Arc::new(Mutex::new(read_originals::OriginalsReader::new(probe))),
            cancel: Arc::new(AtomicBool::new(false)),
        })
        .clone();
    // (which sidecars to look at, worked out here with the library: they are read with the files, off this thread)
    let plan = read_originals::sidecar_plan(&app.session, &batch);
    let ids: Vec<PhotoId> = batch.iter().map(|u| u.id).collect();
    let worker_cancel = cancel.clone();
    let stopped = cancel.clone();
    let work = move |task: lcc_engine::activity::TaskHandle| {
        task.progress(done_before, total);
        let mut reader = reader.lock().unwrap_or_else(PoisonError::into_inner);
        let mut results = reader.read(batch, &next, &worker_cancel, &|done| task.progress(done_before.saturating_add(done as u64).min(total), total));
        let sidecars = read_originals::read_sidecars(&mut results, &plan, &worker_cancel);
        // (which of the files that couldn't be read aren't there: looked at here, off the UI thread)
        let away = read_originals::away(&results);
        (results, away, sidecars)
    };
    let done = move |app: &mut LccApp, ctx: &egui::Context, (results, away, sidecars): (Vec<_>, Vec<_>, Vec<_>)| {
        if app.session.library_generation() != library {
            return;
        }
        app.ui.originals.running = false;

        if stopped.load(Ordering::Relaxed) {
            app.ui.originals.idle = true;
            app.ui.originals.total = 0;
            app.ui.originals.run = None;
        }
        // an import began while this batch was being read: nothing of it is applied (each photo would count as changed
        // since the import), and it is read again once the import is over
        if app.session.photos_wait_for_import() {
            for id in &ids {
                app.ui.originals.tried.remove(id);
            }
            app.ui.originals.total = 0;
            app.ui.originals.run = None;
            return;
        }
        read_originals::remember_away(&mut app.session, &away);
        match read_originals::apply(&mut app.session, results, sidecars) {
            Ok(r) => {
                for (id, same) in r.duplicates {
                    log::info!("reading originals: photo {} has the same file content as photo {}", id.0, same.0);
                }
                if r.sidecars_disagree > 0 {
                    app.ui.originals.disagree = app.ui.originals.disagree.saturating_add(r.sidecars_disagree);
                    let message = tr_format!(
                        "XMP sidecars that say something other than the catalog: {count}. Those photos are marked as metadata conflicts.",
                        count = app.ui.originals.disagree
                    );
                    app.toast(ctx, message);
                }
            }
            Err(e) => log::warn!("reading originals: {e}"),
        }
    };
    // (a worker that died never reaches `done`, the step that lets the next batch start: it stops the
    // reading for this library, with the reason, instead of leaving it "running" for good)
    let died = move |app: &mut LccApp, _ctx: &egui::Context, why: String| {
        log::warn!("reading originals: {why}");
        if app.session.library_generation() != library {
            return;
        }
        app.ui.originals.running = false;
        app.ui.originals.idle = true;
        app.ui.originals.total = 0;
        app.ui.originals.run = None;
    };
    if let Err(e) = crate::tasks::spawn_tracked_died(app, LABEL, "readOriginals", cancel, work, done, died) {
        log::warn!("{e}");
        app.ui.originals.running = false;
        app.ui.originals.idle = true;
    }
}
