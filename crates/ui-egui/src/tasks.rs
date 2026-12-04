//! Background tasks for commands whose file-system work can take long on a slow or offline drive
//! (Find Missing Photos walking a folder, listing the auto-import folder…): the work runs on a
//! worker thread and its result is applied on the UI thread between frames, so the window keeps
//! answering. Imports, scans, exports and preview builds have their own tasks with progress. Every task shows in the
//! activity stack while it runs ([`Row::Show`], with the reason it can't be stopped when it can't), except one that
//! says why it has no row ([`Row::None`]: the auto-import listing, which runs every few seconds).

use std::sync::mpsc::{Receiver, TryRecvError, channel};

use lcc_engine::activity::Cancel;

use crate::LccApp;

/// Applies a task's result to the app (on the UI thread).
type Finish = Box<dyn FnOnce(&mut LccApp, &egui::Context) + Send>;

struct Task {
    label: String,
    rx: Receiver<Finish>,
    /// Its row in the activity stack (none for quiet tasks); goes with the task.
    _guard: Option<lcc_engine::activity::TaskGuard>,
}

/// The background tasks in flight.
#[derive(Default)]
pub struct Tasks {
    running: Vec<Task>,
    /// Repaints the window when a task finishes (set every frame).
    pub(crate) repaint: Option<egui::Context>,
    /// Tests: how long [`spawn_tracked`]'s work waits before it starts, so a stop lands first.
    #[cfg(test)]
    pub(crate) start_delay: Option<std::time::Duration>,
}

impl Tasks {
    pub fn is_empty(&self) -> bool {
        self.running.is_empty()
    }

    /// What is running (`ui.inspect` → `tasks`).
    pub fn labels(&self) -> Vec<String> {
        self.running.iter().map(|t| t.label.clone()).collect()
    }

    pub fn is_running(&self, label: &str) -> bool {
        self.running.iter().any(|t| t.label == label)
    }
}

/// The activity row of work started by [`spawn`].
pub enum Row {
    /// The activity stack shows the task (a kind, and [`Cancel::MustFinish`] or [`Cancel::Drop`] saying why it can't
    /// be stopped), without a count and without ✕.
    Show(&'static str, Cancel),
    /// No row, for the reason given: work too short or too frequent for one to be more than a flicker.
    None(&'static str),
}

/// Run `work` on a worker thread, then `done(app, ctx, result)` on the UI thread (in the browser
/// build, which has no threads, `work` runs at once and `done` on the next frame). `row` is the activity row
/// `label` shows meanwhile, or the reason there is none. Work that has a step to stop at goes through
/// [`spawn_tracked`] instead.
pub fn spawn<T: Send + 'static>(
    app: &mut LccApp,
    label: &str,
    row: Row,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut LccApp, &egui::Context, T) + Send + 'static,
) -> Result<(), String> {
    let guard = match row {
        Row::Show(kind, cancel) => Some(app.session.activity.start(kind, label, cancel)),
        Row::None(_) => None,
    };
    start(app, label, guard, work, done)
}

/// [`spawn`] for a task with progress that can stop: its row (`kind`, `label`) adopts `cancel`,
/// the flag `work` checks, so the row's ✕ and `activity.cancel` stop it; `work` reports progress
/// through the handle it is given.
pub fn spawn_tracked<T: Send + 'static>(
    app: &mut LccApp,
    label: &str,
    kind: &'static str,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    work: impl FnOnce(lcc_engine::activity::TaskHandle) -> T + Send + 'static,
    done: impl FnOnce(&mut LccApp, &egui::Context, T) + Send + 'static,
) -> Result<(), String> {
    let guard = app.session.activity.start(kind, label, Cancel::Flag(cancel));
    let handle = guard.handle();
    #[cfg(test)]
    let delay = app.tasks.start_delay;
    start(
        app,
        label,
        Some(guard),
        move || {
            #[cfg(test)]
            if let Some(d) = delay {
                std::thread::sleep(d);
            }
            work(handle)
        },
        done,
    )
}

/// Run `work` on a worker thread and list it in `app.tasks` with its activity row (if any).
fn start<T: Send + 'static>(
    app: &mut LccApp,
    label: &str,
    guard: Option<lcc_engine::activity::TaskGuard>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut LccApp, &egui::Context, T) + Send + 'static,
) -> Result<(), String> {
    let (tx, rx) = channel::<Finish>();
    let repaint = app.tasks.repaint.clone();
    let job = move || {
        let t = work();
        let _ = tx.send(Box::new(move |app: &mut LccApp, ctx: &egui::Context| done(app, ctx, t)));
        if let Some(c) = repaint {
            c.request_repaint();
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new().name(format!("lc-task-{label}")).spawn(job).map_err(|e| format!("{label}: could not start: {e}"))?;
    #[cfg(target_arch = "wasm32")]
    job();
    app.tasks.running.push(Task { label: label.to_string(), rx, _guard: guard });
    Ok(())
}

/// Apply finished tasks (called every frame).
pub fn poll(app: &mut LccApp, ctx: &egui::Context) {
    app.tasks.repaint = Some(ctx.clone());
    let mut i = 0;
    while i < app.tasks.running.len() {
        let Some(task) = app.tasks.running.get(i) else { break };
        match task.rx.try_recv() {
            Ok(finish) => {
                app.tasks.running.remove(i);
                finish(app, ctx);
            }
            Err(TryRecvError::Empty) => i += 1,
            Err(TryRecvError::Disconnected) => {
                // the worker died (a panic, already logged)
                let t = app.tasks.running.remove(i);
                app.toast_error(ctx, crate::i18n::tr_format!("{} failed", t.label));
            }
        }
    }
    if !app.tasks.is_empty() {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}

/// Wait for every task and apply it (tests, and commands asked to `wait`). `false` on timeout.
pub fn wait(app: &mut LccApp, ctx: &egui::Context, timeout: std::time::Duration) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let t0 = std::time::Instant::now();
        loop {
            poll(app, ctx);
            if app.tasks.is_empty() {
                return true;
            }
            if t0.elapsed() > timeout {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        // tasks ran inline: their results are already waiting
        let _ = timeout;
        poll(app, ctx);
        app.tasks.is_empty()
    }
}

/// Wait for a specific task by label and apply finished tasks. Returns `true` once the labeled
/// task finishes (or is removed), or `false` on timeout. Other background tasks may continue running.
pub fn wait_for(app: &mut LccApp, ctx: &egui::Context, label: &str, timeout: std::time::Duration) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let t0 = std::time::Instant::now();
        loop {
            poll(app, ctx);
            if !app.tasks.is_running(label) {
                return true;
            }
            if t0.elapsed() > timeout {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = timeout;
        poll(app, ctx);
        !app.tasks.is_running(label)
    }
}

#[cfg(test)]
mod worker_died_tests {
    use super::*;

    #[test]
    fn a_task_whose_worker_died_says_so_as_an_error() {
        let mut app = crate::LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
        let ctx = egui::Context::default();
        let (tx, rx) = channel::<Finish>();
        drop(tx);
        app.tasks.running.push(Task { label: "Find Missing Photos".into(), rx, _guard: None });
        poll(&mut app, &ctx);
        assert!(app.tasks.running.is_empty());
        assert!(matches!(app.ui.toast().map(|t| t.kind), Some(crate::ToastKind::Error)), "a failure is an error message: {:?}", app.ui.toasts);
    }
}
