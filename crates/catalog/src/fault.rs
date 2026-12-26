//! Fault points for tests (this crate's, and with the `test-support` feature those of the crates above it): ways an apply
//! goes wrong that no op reaches by itself. Armed per thread, so tests that run side by side do not meet each other's.
//! Not part of any build of the app.

use std::cell::Cell;

/// What goes wrong in the next apply of the thread that armed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The next batch that fails cannot take back what it had applied: its earlier ops stay ([`crate::Catalog::is_suspect`]).
    RollbackFails,
    /// The next apply panics half way, as a bug in an op would.
    PanicInApply,
}

thread_local! {
    static ARMED: Cell<Option<Fault>> = const { Cell::new(None) };
}

/// Arm `fault` for the next apply on this thread (once).
pub fn arm(fault: Fault) {
    ARMED.with(|a| a.set(Some(fault)));
}

/// Take back whatever is armed on this thread.
pub fn disarm() {
    ARMED.with(|a| a.set(None));
}

fn take(fault: Fault) -> bool {
    ARMED.with(|a| {
        let hit = a.get() == Some(fault);
        if hit {
            a.set(None);
        }
        hit
    })
}

/// The rollback of a failed batch is about to take back an op: whether it fails instead.
pub(crate) fn rollback_fails() -> bool {
    take(Fault::RollbackFails)
}

/// An apply is under way: panics when [`Fault::PanicInApply`] is armed.
#[allow(clippy::panic)]
pub(crate) fn panic_in_apply() {
    if take(Fault::PanicInApply) {
        panic!("fault point: a panic in the middle of an apply");
    }
}
