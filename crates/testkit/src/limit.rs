//! A limit too large to reach in a test, lowered for the calling thread. The code under test asks for it through a
//! function that is the plain constant outside tests (`#[cfg(test)]` calls [`or`]); the constant's own value is pinned by
//! the test that lowers it.

use std::cell::RefCell;

thread_local! {
    static LOWERED: RefCell<Vec<(&'static str, usize)>> = const { RefCell::new(Vec::new()) };
}

/// The limit `key` as lowered for this thread, else `real`.
pub fn or(key: &'static str, real: usize) -> usize {
    LOWERED.with(|l| l.borrow().iter().rev().find(|(k, _)| *k == key).map_or(real, |(_, to)| *to))
}

/// Lower `key` to `to` on this thread until the answer is dropped.
#[must_use]
pub fn lower(key: &'static str, to: usize) -> Lowered {
    LOWERED.with(|l| l.borrow_mut().push((key, to)));
    Lowered
}

/// Gives the last lowering up when dropped.
#[derive(Debug)]
pub struct Lowered;

impl Drop for Lowered {
    fn drop(&mut self) {
        LOWERED.with(|l| l.borrow_mut().pop());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_limit_is_lowered_until_the_guard_goes_and_only_on_its_thread() {
        assert_eq!(super::or("a", 9), 9);
        let guard = super::lower("a", 2);
        assert_eq!((super::or("a", 9), super::or("b", 9)), (2, 9));
        assert_eq!(std::thread::spawn(|| super::or("a", 9)).join().ok(), Some(9));
        drop(guard);
        assert_eq!(super::or("a", 9), 9);
    }
}
