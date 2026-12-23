//! A tall strip (1 x 200000 pixels) is resampled transposed so that the row-pass intermediate is `w' * side * 3`
//! floats, not `h * side * 3`: at `side` 1024 the second is about 2.4 GB. The largest single allocation of the
//! preprocessing is measured with a counting allocator. One test per binary (the allocator is global).

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counting;

static LARGEST: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is forwarded unchanged to the system allocator; the counter is a plain atomic that never
// allocates. Test-only (the product crates forbid `unsafe`).
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LARGEST.fetch_max(l.size(), Ordering::Relaxed);
        // SAFETY: same contract as ours.
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        LARGEST.fetch_max(l.size(), Ordering::Relaxed);
        // SAFETY: same contract as ours.
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        LARGEST.fetch_max(new, Ordering::Relaxed);
        // SAFETY: same contract as ours.
        unsafe { System.realloc(p, l, new) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // SAFETY: same contract as ours.
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

#[test]
fn a_tall_strip_never_allocates_an_intermediate_sized_by_its_height() {
    let h = 200_000usize;
    let side = 1024usize;
    let strip: Vec<u8> = (0..h * 3).map(|i| (i / 3 % 251) as u8).collect();
    LARGEST.store(0, Ordering::Relaxed);
    let out =
        lcc_segment::mask::preprocess_normalized(&strip, 1, h, side, lcc_segment::mask::IMAGENET_MEAN, lcc_segment::mask::IMAGENET_STD).unwrap();
    let largest = LARGEST.load(Ordering::Relaxed);
    assert_eq!(out.len(), 3 * side * side);
    // the output itself is 12 MiB; the height-sized intermediate would be h * side * 3 * 4 = 2.4 GB
    let limit = 64 << 20;
    assert!(largest < limit, "largest single allocation {largest} bytes (limit {limit})");
}
