//! Graphics driver calls with a time limit. A driver that never answers cannot be interrupted: the call is made on a
//! thread of its own, and that thread is left behind when the limit passes.

use std::time::Duration;

/// How a call ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Waited<T> {
    Done(T),
    /// No answer within the limit; the thread still waits in the driver.
    TimedOut,
    /// It panicked, or no thread could be started for it.
    Failed,
}

/// `f`, on a thread of its own when there is a `limit` to give up at.
#[cfg(not(target_arch = "wasm32"))]
pub fn within<T: Send + 'static>(limit: Option<Duration>, f: impl FnOnce() -> T + Send + 'static) -> Waited<T> {
    use std::sync::mpsc;
    let Some(limit) = limit else {
        return std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_or(Waited::Failed, Waited::Done);
    };
    let (tx, rx) = mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new().name("lc-gpu-bounded".into()).spawn(move || {
        // (a panic drops the sender; an answer after the limit is kept, never dropped into the driver that just hung)
        if let Err(mpsc::SendError(late)) = tx.send(f()) {
            std::mem::forget(late);
        }
    });
    if spawned.is_err() {
        return Waited::Failed;
    }
    match rx.recv_timeout(limit) {
        Ok(v) => Waited::Done(v),
        Err(mpsc::RecvTimeoutError::Timeout) => Waited::TimedOut,
        Err(mpsc::RecvTimeoutError::Disconnected) => Waited::Failed,
    }
}

/// The web has no threads to leave a call on, and no driver to hang in.
#[cfg(target_arch = "wasm32")]
pub fn within<T: Send + 'static>(_limit: Option<Duration>, f: impl FnOnce() -> T + Send + 'static) -> Waited<T> {
    Waited::Done(f())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_that_never_returns_is_given_up_on_and_a_slow_one_is_not() {
        // far longer than the limit: a driver that never answers
        let stuck = within(Some(Duration::from_millis(20)), || std::thread::sleep(Duration::from_secs(5)));
        assert_eq!(stuck, Waited::TimedOut);
        let slow = within(Some(Duration::from_secs(60)), || {
            std::thread::sleep(Duration::from_millis(40));
            7
        });
        assert_eq!(slow, Waited::Done(7));
        assert_eq!(within(None, || 1), Waited::Done(1));
    }
}
