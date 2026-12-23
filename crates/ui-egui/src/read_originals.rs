use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use lcc_catalog::PhotoId;
use lcc_engine::cmd::read_originals;

use crate::LccApp;

pub const LABEL: &str = "Reading originals";

pub const BATCH: usize = 500;

#[derive(Clone, Debug, Default)]
pub struct OriginalsState {
    library: Option<u64>,

    tried: HashSet<PhotoId>,

    /// `tried` holds the photos whose originals were away when last tried (issue #2236).
    seeded: bool,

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
    // it, and taking the import back would find each one read as changed since. (`library.readOriginals` still reads.)
    #[cfg(not(target_arch = "wasm32"))]
    if app.session.import_active() || !app.session.unfinished_imports().is_empty() {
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
    let done = move |app: &mut LccApp, _ctx: &egui::Context, (results, away, sidecars): (Vec<_>, Vec<_>, Vec<_>)| {
        if app.session.library_generation() != library {
            return;
        }
        app.ui.originals.running = false;

        if stopped.load(Ordering::Relaxed) {
            app.ui.originals.idle = true;
            app.ui.originals.total = 0;
            app.ui.originals.run = None;
        }
        read_originals::remember_away(&mut app.session, &away);
        match read_originals::apply(&mut app.session, results, sidecars) {
            Ok(r) => {
                for (id, same) in r.duplicates {
                    log::info!("reading originals: photo {} has the same file content as photo {}", id.0, same.0);
                }
            }
            Err(e) => log::warn!("reading originals: {e}"),
        }
    };
    // (a worker that died never reaches `done`, the step that lets the next batch start: it stops the
    // reading for this library, with the reason, instead of leaving it "running" for good)
    let died = |app: &mut LccApp, _ctx: &egui::Context, why: String| {
        log::warn!("reading originals: {why}");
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
