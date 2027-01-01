//! Fault points for tests (this crate's, and with the `test-support` feature those of the crates above it). Armed per
//! thread, so tests that run side by side do not meet each other's. Not part of any build of the app.
//!
//! Two kinds:
//!
//! - [`Fault`]: a way an apply goes wrong that no op reaches by itself (a rollback that fails, a panic half way);
//! - **named points** ([`hit`], [`io`]): a place in the steps of an import's turn and of the checkpoint that can be made to
//!   fail, run out of room, panic or end the process ([`Action`]). An undisturbed run lists the points it passed, in
//!   order and with repeats ([`start_listing`], [`take_passed`]); a test that arms the `n`th pass of each of them reaches
//!   every step, and a step added later is reached by itself.

use std::cell::{Cell, RefCell};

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

/// What an armed point does when it is passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// The step fails as an I/O error does ([`io`]); where the step has no error to return, nothing happens.
    Fail,
    /// The step fails as a full drive does (an I/O error of kind [`std::io::ErrorKind::StorageFull`]).
    Full,
    /// A panic at the point.
    Panic,
    /// The process ends at once, without unwinding or closing anything ([`std::process::abort`]): a test that starts itself
    /// again as a child reads what the point left behind.
    Abort,
}

struct Armed {
    point: String,
    /// Passes of the point still to go by before it fires.
    skip: usize,
    action: Action,
}

#[derive(Default)]
struct Points {
    armed: Vec<Armed>,
    listing: bool,
    passed: Vec<&'static str>,
}

thread_local! {
    static POINTS: RefCell<Points> = RefCell::new(Points::default());
}

/// Fire `action` at the pass of `point` that comes after `skip` others (`0`: the next one), once, on this thread.
pub fn arm_point(point: &str, skip: usize, action: Action) {
    POINTS.with(|p| p.borrow_mut().armed.push(Armed { point: point.to_string(), skip, action }));
}

/// Take back every armed point of this thread (what is armed but not yet passed, and the list of passes).
pub fn disarm_points() {
    POINTS.with(|p| *p.borrow_mut() = Points::default());
}

/// Begin listing the points this thread passes (forgetting an earlier list).
pub fn start_listing() {
    POINTS.with(|p| {
        let mut p = p.borrow_mut();
        p.listing = true;
        p.passed.clear();
    });
}

/// The points passed since [`start_listing`], in order (a point passed twice is listed twice), and stop listing.
pub fn take_passed() -> Vec<&'static str> {
    POINTS.with(|p| {
        let mut p = p.borrow_mut();
        p.listing = false;
        std::mem::take(&mut p.passed)
    })
}

/// Pass `point`. `Some(action)` when it fires and the action is for the caller to carry out ([`Action::Fail`],
/// [`Action::Full`]); a panic or an abort is carried out here.
#[allow(clippy::panic)]
pub fn hit(point: &'static str) -> Option<Action> {
    let fired = POINTS.with(|p| {
        let mut p = p.borrow_mut();
        if p.listing {
            p.passed.push(point);
        }
        let i = p.armed.iter().position(|a| a.point == point)?;
        let a = p.armed.get_mut(i)?;
        if a.skip > 0 {
            a.skip = a.skip.saturating_sub(1);
            return None;
        }
        Some(p.armed.remove(i).action)
    })?;
    match fired {
        Action::Panic => panic!("fault point: a panic at `{point}`"),
        Action::Abort => std::process::abort(),
        other => Some(other),
    }
}

/// [`hit`] for a step that returns an I/O result.
pub fn io(point: &'static str) -> std::io::Result<()> {
    match hit(point) {
        Some(Action::Full) => Err(std::io::Error::new(std::io::ErrorKind::StorageFull, format!("fault point `{point}`: no space left"))),
        Some(_) => Err(std::io::Error::other(format!("fault point `{point}`: a write failed"))),
        None => Ok(()),
    }
}
