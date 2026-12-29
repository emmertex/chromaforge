use std::sync::mpsc::{Receiver, TryRecvError, channel};

use lcc_engine::activity::Cancel;

use crate::LccApp;

type Finish = Box<dyn FnOnce(&mut LccApp, &egui::Context) + Send>;

/// What a task's owner does when its worker died (panicked, or ended without a result): given the
/// message ([`lcc_engine::guard::catch`]'s), it frees whatever the owner holds while the task runs (a
/// busy flag, a "loading" state) and says what happened. A task without one gets an error message.
pub type Died = Box<dyn FnOnce(&mut LccApp, &egui::Context, String) + Send>;

/// How a worker ended.
enum Outcome {
    /// With a result: the task's `done` step, ready to run.
    Done(Finish),
    /// By panicking, with the panic's message.
    Died(String),
}

struct Task {
    label: String,
    rx: Receiver<Outcome>,
    /// What to do when the worker died ([`Died`]).
    died: Option<Died>,

    _guard: Option<lcc_engine::activity::TaskGuard>,
}

#[derive(Default)]
pub struct Tasks {
    running: Vec<Task>,

    pub(crate) repaint: Option<egui::Context>,
    /// Tests: how long [`spawn_tracked`]'s work waits before it starts, so a stop lands first.
    #[cfg(test)]
    pub(crate) start_delay: Option<std::time::Duration>,
    /// Tests: a slideshow export's worker dies (unwinds) as soon as it reports progress, to prove the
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

pub enum Row {
    Show(&'static str, Cancel),
    None(&'static str),
}
/// Run `work` on a worker thread, then `done` with its result on the UI thread. A panic in `work`
/// does not unwind into the app: the task ends with an error message (and no `done`). A task that
/// holds something while it runs uses [`spawn_died`], which also frees it.
pub fn spawn<T: Send + 'static>(
    app: &mut LccApp,
    label: &str,
    row: Row,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut LccApp, &egui::Context, T) + Send + 'static,
) -> Result<(), String> {
    spawn_with(app, label, row, work, done, None)
}

/// [`spawn`] with what to do when the worker died ([`Died`]).
pub fn spawn_died<T: Send + 'static>(
    app: &mut LccApp,
    label: &str,
    row: Row,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut LccApp, &egui::Context, T) + Send + 'static,
    died: impl FnOnce(&mut LccApp, &egui::Context, String) + Send + 'static,
) -> Result<(), String> {
    spawn_with(app, label, row, work, done, Some(Box::new(died)))
}

fn spawn_with<T: Send + 'static>(
    app: &mut LccApp,
    label: &str,
    row: Row,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut LccApp, &egui::Context, T) + Send + 'static,
    died: Option<Died>,
) -> Result<(), String> {
    let guard = match row {
        Row::Show(kind, cancel) => Some(app.session.activity.start(kind, label, cancel)),
        Row::None(_) => None,
    };
    start(app, label, guard, work, done, died)
}

pub fn spawn_tracked<T: Send + 'static>(
    app: &mut LccApp,
    label: &str,
    kind: &'static str,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    work: impl FnOnce(lcc_engine::activity::TaskHandle) -> T + Send + 'static,
    done: impl FnOnce(&mut LccApp, &egui::Context, T) + Send + 'static,
) -> Result<(), String> {
    spawn_tracked_with(app, label, kind, cancel, work, done, None).map(|_| ())
}

/// [`spawn`] with a row of `kind` whose `cancel` is any kind (a [`spawn_tracked`] row is always a flag) and whose
/// progress the work reports through the handle it is given, in `unit`.
pub fn spawn_with_handle<T: Send + 'static>(
    app: &mut LccApp,
    label: &str,
    (kind, cancel, unit): (&'static str, Cancel, lcc_engine::activity::Unit),
    work: impl FnOnce(lcc_engine::activity::TaskHandle) -> T + Send + 'static,
    done: impl FnOnce(&mut LccApp, &egui::Context, T) + Send + 'static,
) -> Result<(), String> {
    spawn_handle_with(app, label, (kind, cancel, unit), work, done, None)
}

/// [`spawn_with_handle`] with what to do when the worker died ([`Died`]): for work whose effects so far must still be
/// applied (files already moved by a worker that died part way).
pub fn spawn_with_handle_died<T: Send + 'static>(
    app: &mut LccApp,
    label: &str,
    row: (&'static str, Cancel, lcc_engine::activity::Unit),
    work: impl FnOnce(lcc_engine::activity::TaskHandle) -> T + Send + 'static,
    done: impl FnOnce(&mut LccApp, &egui::Context, T) + Send + 'static,
    died: impl FnOnce(&mut LccApp, &egui::Context, String) + Send + 'static,
) -> Result<(), String> {
    spawn_handle_with(app, label, row, work, done, Some(Box::new(died)))
}

fn spawn_handle_with<T: Send + 'static>(
    app: &mut LccApp,
    label: &str,
    (kind, cancel, unit): (&'static str, Cancel, lcc_engine::activity::Unit),
    work: impl FnOnce(lcc_engine::activity::TaskHandle) -> T + Send + 'static,
    done: impl FnOnce(&mut LccApp, &egui::Context, T) + Send + 'static,
    died: Option<Died>,
) -> Result<(), String> {
    let guard = app.session.activity.start(kind, label, cancel);
    guard.set_unit(unit);
    let handle = guard.handle();
    start(app, label, Some(guard), move || work(handle), done, died)
}

/// [`spawn_tracked`] with what to do when the worker died ([`Died`]): for a task whose owner holds a
/// busy flag until `done`, which a dead worker never reaches.
pub fn spawn_tracked_died<T: Send + 'static>(
    app: &mut LccApp,
    label: &str,
    kind: &'static str,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    work: impl FnOnce(lcc_engine::activity::TaskHandle) -> T + Send + 'static,
    done: impl FnOnce(&mut LccApp, &egui::Context, T) + Send + 'static,
    died: impl FnOnce(&mut LccApp, &egui::Context, String) + Send + 'static,
) -> Result<(), String> {
    spawn_tracked_with(app, label, kind, cancel, work, done, Some(Box::new(died))).map(|_| ())
}

fn spawn_tracked_with<T: Send + 'static>(
    app: &mut LccApp,
    label: &str,
    kind: &'static str,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    work: impl FnOnce(lcc_engine::activity::TaskHandle) -> T + Send + 'static,
    done: impl FnOnce(&mut LccApp, &egui::Context, T) + Send + 'static,
    died: Option<Died>,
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
        died,
    )?;
    Ok(id)
}

/// [`spawn_tracked_died`] that says which activity row it made (a command's reply names it).
pub fn spawn_tracked_id<T: Send + 'static>(
    app: &mut LccApp,
    label: &str,
    kind: &'static str,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    work: impl FnOnce(lcc_engine::activity::TaskHandle) -> T + Send + 'static,
    done: impl FnOnce(&mut LccApp, &egui::Context, T) + Send + 'static,
    died: impl FnOnce(&mut LccApp, &egui::Context, String) + Send + 'static,
) -> Result<u64, String> {
    spawn_tracked_with(app, label, kind, cancel, work, done, Some(Box::new(died)))
}

fn start<T: Send + 'static>(
    app: &mut LccApp,
    label: &str,
    guard: Option<lcc_engine::activity::TaskGuard>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut LccApp, &egui::Context, T) + Send + 'static,
    died: Option<Died>,
) -> Result<(), String> {
    let (tx, rx) = channel::<Outcome>();
    let repaint = app.tasks.repaint.clone();
    let what = label.to_string();
    let job = move || {
        // a panic in `work` is a result like any other (AGENTS.md: caught around import and export): it
        // would otherwise end the thread before `done`, which clears the owner's busy flag
        let outcome = match lcc_engine::guard::catch(&what, work) {
            Ok(t) => Outcome::Done(Box::new(move |app: &mut LccApp, ctx: &egui::Context| done(app, ctx, t))),
            Err(message) => Outcome::Died(message),
        };
        let _ = tx.send(outcome);
        if let Some(c) = repaint {
            c.request_repaint();
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new().name(format!("lc-task-{label}")).spawn(job).map_err(|e| format!("{label}: could not start: {e}"))?;
    #[cfg(target_arch = "wasm32")]
    job();
    app.tasks.running.push(Task { label: label.to_string(), rx, died, _guard: guard });
    Ok(())
}

pub fn poll(app: &mut LccApp, ctx: &egui::Context) {
    app.tasks.repaint = Some(ctx.clone());
    let mut i = 0;
    while i < app.tasks.running.len() {
        let Some(task) = app.tasks.running.get(i) else { break };
        match task.rx.try_recv() {
            Ok(Outcome::Done(finish)) => {
                app.tasks.running.remove(i);
                finish(app, ctx);
            }
            Ok(Outcome::Died(message)) => {
                let t = app.tasks.running.remove(i);
                died(app, ctx, t, message);
            }
            Err(TryRecvError::Empty) => i += 1,
            Err(TryRecvError::Disconnected) => {
                // the worker's thread ended without sending anything (it was killed, or the build cannot unwind)
                let t = app.tasks.running.remove(i);
                let message = format!("{} failed unexpectedly: the worker ended without a result", t.label);
                log::error!("{message}");
                died(app, ctx, t, message);
            }
        }
    }
    if !app.tasks.is_empty() {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}

/// A task whose worker died: its owner's [`Died`] step, else an error message in the user's
/// language, with what `message` ([`lcc_engine::guard::catch`]'s, or [`poll`]'s) says went wrong as
/// its detail.
fn died(app: &mut LccApp, ctx: &egui::Context, mut task: Task, message: String) {
    match task.died.take() {
        Some(step) => step(app, ctx, message),
        None => {
            let detail = message.strip_prefix(&format!("{} failed unexpectedly: ", task.label)).unwrap_or(&message);
            let message = format!("{}: {detail}", crate::i18n::tr_format!("{} failed", task.label));
            app.toast_error(ctx, message);
        }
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    fn demo_app() -> (LccApp, egui::Context) {
        (crate::LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default()), egui::Context::default())
    }

    /// Poll until the task list is empty.
    fn finish(app: &mut LccApp, ctx: &egui::Context) {
        assert!(wait(app, ctx, std::time::Duration::from_secs(20)), "the task did not end");
    }

    #[test]
    fn a_task_whose_worker_ended_without_a_result_says_so_as_an_error() {
        let (mut app, ctx) = demo_app();
        let (tx, rx) = channel::<Outcome>();
        drop(tx);
        app.tasks.running.push(Task { label: "Find Missing Photos".into(), rx, died: None, _guard: None });
        poll(&mut app, &ctx);
        assert!(app.tasks.running.is_empty());
        assert!(matches!(app.ui.toast().map(|t| t.kind), Some(crate::ToastKind::Error)), "a failure is an error message: {:?}", app.ui.toasts);
    }

    /// A worker that panics ends the task with an error that says why, whoever spawned it: the app does
    /// not unwind, the row is gone, and `done` does not run on a result that does not exist.
    #[test]
    fn a_panicking_worker_ends_the_task_with_its_message_for_every_kind_of_spawn() {
        let ran = Arc::new(AtomicBool::new(false));
        for kind in ["spawn", "spawn_tracked"] {
            let (mut app, ctx) = demo_app();
            let flag = ran.clone();
            let done = move |_: &mut LccApp, _: &egui::Context, _: u8| flag.store(true, Ordering::SeqCst);
            let work = || -> u8 { std::panic::resume_unwind(Box::new("the worker fell over")) };
            match kind {
                "spawn" => spawn(&mut app, "Lonely Task", Row::None("test"), work, done).unwrap(),
                _ => spawn_tracked(&mut app, "Lonely Task", "test", Default::default(), move |_| work(), done).unwrap(),
            }
            finish(&mut app, &ctx);
            assert!(app.session.activity.list().is_empty(), "{kind}: its row is gone");
            let toast = app.ui.toast().cloned().unwrap_or_else(|| panic!("{kind}: no message"));
            assert_eq!(toast.kind, crate::ToastKind::Error);
            assert!(toast.text.contains("Lonely Task") && toast.text.contains("the worker fell over"), "{kind}: {}", toast.text);
        }
        assert!(!ran.load(Ordering::SeqCst), "done ran on a result that was never made");
    }

    /// The owner's own step runs instead of the message, with the message, and frees what it held.
    #[test]
    fn a_dying_worker_runs_its_owners_died_step_so_a_busy_flag_is_freed() {
        let (mut app, ctx) = demo_app();
        app.print.busy = true;
        spawn_tracked_died(
            &mut app,
            "Printing",
            "test",
            Default::default(),
            |_| -> u8 { std::panic::resume_unwind(Box::new("the printer driver fell over")) },
            |app, _, _| app.print.busy = false,
            |app, ctx, why| {
                app.print.busy = false;
                app.toast_error(ctx, why);
            },
        )
        .unwrap();
        finish(&mut app, &ctx);
        assert!(!app.print.busy, "the busy flag outlived its worker");
        assert!(app.ui.toast().is_some_and(|t| t.text.contains("the printer driver fell over")));

        // and one that finishes frees it through `done`, not `died`
        let (mut app, ctx) = demo_app();
        app.print.busy = true;
        let died_ran = Arc::new(AtomicBool::new(false));
        let flag = died_ran.clone();
        spawn_died(
            &mut app,
            "Finds",
            Row::None("test"),
            || 5u8,
            |app, _, n| app.print.busy = n != 5,
            move |_, _, _| flag.store(true, Ordering::SeqCst),
        )
        .unwrap();
        finish(&mut app, &ctx);
        assert!(!app.print.busy && !died_ran.load(Ordering::SeqCst));
    }
}
