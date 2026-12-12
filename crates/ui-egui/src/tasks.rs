use std::sync::mpsc::{Receiver, TryRecvError, channel};

use lcc_engine::activity::Cancel;

use crate::LccApp;

type Finish = Box<dyn FnOnce(&mut LccApp, &egui::Context) + Send>;

struct Task {
    label: String,
    rx: Receiver<Finish>,

    _guard: Option<lcc_engine::activity::TaskGuard>,
}

#[derive(Default)]
pub struct Tasks {
    running: Vec<Task>,

    pub(crate) repaint: Option<egui::Context>,
    /// Tests: how long [`spawn_tracked`]'s work waits before it starts, so a stop lands first.
    #[cfg(test)]
    pub(crate) start_delay: Option<std::time::Duration>,
    /// Tests: a slideshow export's worker dies (unwinds) as soon as it starts, to prove the
    /// export's busy flag and activity row do not outlive it.
    #[cfg(test)]
    pub(crate) worker_dies: bool,
}

impl Tasks {
    pub fn is_empty(&self) -> bool {
        self.running.is_empty()
    }

    pub fn labels(&self) -> Vec<String> {
        self.running.iter().map(|t| t.label.clone()).collect()
    }

    pub fn is_running(&self, label: &str) -> bool {
        self.running.iter().any(|t| t.label == label)
    }
}

/// Run `work` (on a worker thread) so a panic in it ends as `died(message)`, a result like any
/// other, instead of unwinding past the code that sends the task's `done` step: without that the
/// caller's busy flag is never cleared, and every later task of its kind is refused until the app
/// restarts (AGENTS.md: a panic is caught around import and export).
pub fn guarded<T>(work: impl FnOnce() -> T, died: impl FnOnce(String) -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
        Ok(v) => v,
        Err(payload) => {
            let why = payload.downcast_ref::<&str>().map(|s| (*s).to_string()).or_else(|| payload.downcast_ref::<String>().cloned());
            died(why.unwrap_or_else(|| "no message".into()))
        }
    }
}

pub enum Row {
    Show(&'static str, Cancel),
    None(&'static str),
}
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

/// [`spawn_tracked`] that says which activity row it made (a command's reply names it).
pub fn spawn_tracked_id<T: Send + 'static>(
    app: &mut LccApp,
    label: &str,
    kind: &'static str,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    work: impl FnOnce(lcc_engine::activity::TaskHandle) -> T + Send + 'static,
    done: impl FnOnce(&mut LccApp, &egui::Context, T) + Send + 'static,
) -> Result<u64, String> {
    let guard = app.session.activity.start(kind, label, Cancel::Flag(cancel));
    let (id, handle) = (guard.id(), guard.handle());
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
    )?;
    Ok(id)
}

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
                let t = app.tasks.running.remove(i);
                app.toast_error(ctx, crate::i18n::tr_format!("{} failed", t.label));
            }
        }
    }
    if !app.tasks.is_empty() {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}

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
        let _ = timeout;
        poll(app, ctx);
        app.tasks.is_empty()
    }
}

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
    fn a_panicking_worker_ends_as_a_result_not_an_unwind() {
        assert_eq!(guarded(|| 7, |_| 0), 7);
        let r = guarded(|| -> Result<u8, String> { std::panic::resume_unwind(Box::new("boom")) }, Err);
        assert_eq!(r, Err("boom".to_string()));
        let r = guarded(|| -> Result<u8, String> { std::panic::resume_unwind(Box::new(String::from("owned"))) }, Err);
        assert_eq!(r, Err("owned".to_string()));
        let r = guarded(|| -> Result<u8, String> { std::panic::resume_unwind(Box::new(5_u8)) }, Err);
        assert_eq!(r, Err("no message".to_string()));
    }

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
