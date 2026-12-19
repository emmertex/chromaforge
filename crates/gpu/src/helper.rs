//! Optional second-GPU device for batch/thumbnail work, keeping the editing GPU free for interactive UI.

use std::sync::{Arc, Mutex};

use crate::ctx::Gpu;

#[derive(Default)]
enum State {
    #[default]
    Off,
    Starting(String),
    Ready(Arc<Gpu>),
    Failed(String),
    Lost(String),
}

struct Helper {
    state: State,
    /// Bumped on [`restart`] so stale async setups are discarded.
    epoch: u64,
}

static HELPER: Mutex<Helper> = Mutex::new(Helper { state: State::Off, epoch: 0 });

fn helper() -> std::sync::MutexGuard<'static, Helper> {
    HELPER.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn current() -> Option<Arc<Gpu>> {
    match &helper().state {
        State::Ready(g) => Some(g.clone()),
        _ => None,
    }
}

pub(crate) fn status() -> (&'static str, Option<String>) {
    match &helper().state {
        State::Off => ("off", None),
        State::Starting(name) => ("starting", Some(name.clone())),
        State::Ready(g) => ("ready", Some(g.info.name.clone())),
        State::Failed(why) => ("failed", Some(why.clone())),
        State::Lost(why) => ("lost", Some(why.clone())),
    }
}

pub(crate) fn stop() {
    let mut h = helper();
    h.epoch = h.epoch.wrapping_add(1);
    h.state = State::Off;
}

pub(crate) fn restart(adapter: Option<wgpu::Adapter>) {
    let epoch = {
        let mut h = helper();
        h.epoch = h.epoch.wrapping_add(1);
        h.state = match &adapter {
            Some(a) => State::Starting(a.get_info().name),
            None => State::Off,
        };
        h.epoch
    };
    let Some(adapter) = adapter else { return };
    let backends = wgpu::Backends::from(adapter.get_info().backend);
    let spawned = std::thread::Builder::new().name("lc-gpu-helper".into()).spawn(move || {
        let name = adapter.get_info().name;
        let made = crate::init::create(backends, move || Gpu::on_adapter(&adapter));
        let mut h = helper();
        if h.epoch != epoch {
            return;
        }
        h.state = match made {
            Ok(g) => {
                log::info!("gpu: second graphics card ready: {name}");
                State::Ready(Arc::new(g))
            }
            Err(e) => {
                log::warn!("gpu: the second graphics card ({name}) can't be used: {e}");
                State::Failed(e)
            }
        };
    });
    if let Err(e) = spawned {
        let mut h = helper();
        if h.epoch == epoch {
            h.state = State::Failed(format!("could not start its setup ({e})"));
        }
    }
}

pub(crate) fn lose(generation: u64, reason: &str) -> bool {
    let mut h = helper();
    let State::Ready(g) = &h.state else { return false };
    if g.generation != generation {
        return false;
    }
    let name = g.info.name.clone();
    h.state = State::Lost(reason.to_string());
    drop(h);
    log::error!("gpu: the second graphics card ({name}) failed; batch work goes to the editing card: {reason}");
    crate::slot::event(
        crate::slot::EventKind::Lost,
        format!("The second graphics card ({name}) stopped responding. Exports and previews go on with the graphics card for editing."),
    );
    true
}

pub(crate) fn is_helper(generation: u64) -> bool {
    matches!(&helper().state, State::Ready(g) if g.generation == generation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_card_there_is_no_second_device() {
        restart(None);
        assert!(current().is_none());
        assert_eq!(status().0, "off");
        assert!(!lose(u64::MAX, "test"));
        stop();
        assert_eq!(status().0, "off");
    }
}
