//! The byte-range planner ([`lcc_raw::sparse`]) over synthetic files, with no corpus: a TIFF writer lays out what each test
//! needs (strips of chosen sizes, millions of strips, children of every kind), so the planner's thresholds, its cost and its
//! agreement with the readers it stands in for are checked on every machine, not only where `corpus/raw` is.

use crate::sparse_common::*;
use lcc_raw::sparse::{HeaderPlan, Ranges};
use std::time::Duration;

/// Run `f` on a thread and wait up to `secs` seconds for its answer (the deadline is generous: a stopwatch is never what
/// is asserted, only that the work ends).
fn within<T: Send + 'static>(secs: u64, what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    match rx.recv_timeout(Duration::from_secs(secs)) {
        Ok(v) => v,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("{what}: no answer in {secs} s"),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => panic!("{what}: the worker thread panicked"),
    }
}

/// The order a strip list names its strips in.
#[derive(Clone, Copy, Debug)]
enum Listing {
    /// Lowest offset first.
    Ascending,
    /// Highest offset first: the first listed strip is the last in the file.
    Descending,
}

/// A DNG whose raw IFD lists `n` strips of 8 bytes, 16 bytes apart (so no two touch), each with its byte count, and which
/// has `sub_ifds` child directories of `values_each` out-of-line 8-byte values apiece (every one a range of its own, apart
/// from the next). The strip bytes are 0xA5, the bytes between them 0x5A.
struct StripFile {
    bytes: Vec<u8>,
    /// Where strip `k` (in file order) starts.
    data: u64,
    n: u64,
    /// The listed position of the strip at the lowest offset.
    first_listed: u64,
}

impl StripFile {
    const STRIDE: u64 = 16;
    const LEN: u64 = 8;

    fn strip(&self, k: u64) -> (u64, u64) {
        (self.data + k * Self::STRIDE, self.data + k * Self::STRIDE + Self::LEN)
    }

    fn build(n: u64, listing: Listing, sub_ifds: u64, values_each: u64) -> StripFile {
        let mut t = Tiff::new(false, false);
        let placeholder: Vec<(u64, u64)> = vec![(0, Self::LEN); n as usize];
        let sub = |at: &[u64]| E::pointer(false, lcc_tiff::tags::SUB_IFDS, at);
        let ifd0 = |strips: &[(u64, u64)], subs: &[u64]| {
            let mut e = dng_ifd_entries(false, lcc_tiff::tags::photometric::CFA, strips);
            if !subs.is_empty() {
                e.push(sub(subs));
            }
            e.sort_by_key(|e| e.tag);
            e
        };
        let children = || -> Vec<E> {
            // distinct unknown tags, each an 8-byte ASCII value kept out of line
            (0..values_each).map(|i| E::bytes(40_000 + i as u16, ASCII, b"abcdefg\0".to_vec())).collect()
        };
        let subs_placeholder = vec![0u64; sub_ifds as usize];
        let size0 = t.ifd_size(&ifd0(&placeholder, &subs_placeholder));
        let child_size = if sub_ifds > 0 { t.ifd_size(&children()) } else { 0 };
        let first_child = 8 + size0;
        let child_at: Vec<u64> = (0..sub_ifds).map(|k| first_child + k * child_size).collect();
        let data = (first_child + sub_ifds * child_size).div_ceil(16) * 16;
        let in_file_order: Vec<(u64, u64)> = (0..n).map(|k| (data + k * Self::STRIDE, Self::LEN)).collect();
        let listed: Vec<(u64, u64)> = match listing {
            Listing::Ascending => in_file_order.clone(),
            Listing::Descending => in_file_order.iter().rev().copied().collect(),
        };
        let w = t.write_ifd(&ifd0(&listed, &child_at), 0);
        assert_eq!(w.at, 8);
        for &at in &child_at {
            let w = t.write_ifd(&children(), 0);
            assert_eq!(w.at, at, "the children are laid out where the parent points");
        }
        t.zero_to(data);
        let mut bytes = std::mem::take(&mut t.out);
        let tail = if n == 0 { 0 } else { (n - 1) * Self::STRIDE + Self::LEN };
        let start = bytes.len();
        bytes.resize(start + tail as usize, 0x5A);
        for k in 0..n {
            let a = start + (k * Self::STRIDE) as usize;
            bytes[a..a + Self::LEN as usize].fill(0xA5);
        }
        StripFile { bytes, data, n, first_listed: if matches!(listing, Listing::Ascending) { 0 } else { n.saturating_sub(1) } }
    }
}

/// What a plan run on a [`StripFile`] must have loaded: everything but the strips held back, and of those, per the rule:
/// the first listed strip keeps its first 64 KiB (all of it, being 8 bytes), every other strip is held back whole.
fn assert_only_the_strips_are_held_back(f: &StripFile, run: &Run, checked: &[u64]) {
    let len = f.bytes.len() as u64;
    assert_eq!(run.plan, HeaderPlan::Ready);
    // the first listed strip is the file's strip `first_in_file`
    let kept = if f.first_listed == 0 { 0 } else { f.n - 1 };
    assert_eq!(run.loaded.total(), len - StripFile::LEN * (f.n - 1), "everything but {} strips of 8 bytes", f.n - 1);
    for &k in checked {
        let (a, b) = f.strip(k);
        if k == kept {
            assert!(run.loaded.contains(a, b), "the first listed strip ({k}) is read");
        } else {
            assert!(!run.loaded.overlaps(a, b), "strip {k} ({a}..{b}) is not read");
        }
        if b < len {
            assert!(run.loaded.contains(b, (b + 8).min(len)), "the bytes between strips {k} and {} are read", k + 1);
        }
    }
    assert!(run.rounds <= 8, "the plan took {} rounds", run.rounds);
}

/// Disjoint strips of non-zero length over the bulk threshold are holes; the plan then loads everything between them. A TIFF
/// that lists a million strips used to cost the plan's last round 172 s (a pass over every loaded range per hole) and the
/// caller's per-range inserts another thousand: the plan is now built in one merge and ends well inside the deadline.
#[test]
fn a_million_disjoint_strips_are_planned_in_bounded_time() {
    let n = 1_000_000u64;
    let run = within(60, "the plan of a million strips", move || {
        let f = StripFile::build(n, Listing::Ascending, 0, 0);
        let run = run(&f.bytes, 64 * KIB, 0);
        (f, run)
    });
    let (f, run) = run;
    assert_only_the_strips_are_held_back(&f, &run, &[0, 1, 2, n / 2, n - 2, n - 1]);
}

/// The same with the strips listed from the last in the file to the first (the first listed is the one that keeps its
/// head) and 28,000 out-of-line values, each its own range, in four child directories: the metadata a hole must not lie in
/// is a list of 28,000 ranges tested against a million holes (the product used to be a pass per hole).
#[test]
fn strips_and_many_out_of_line_values_are_planned_in_bounded_time() {
    let n = 1_000_000u64;
    let (f, run) = within(60, "the plan of a million strips and 28,000 values", move || {
        let f = StripFile::build(n, Listing::Descending, 4, 7_000);
        let run = run(&f.bytes, 64 * KIB, 0);
        (f, run)
    });
    assert_only_the_strips_are_held_back(&f, &run, &[0, 1, n / 2, n - 2, n - 1]);
    // every value is read: they lie before the strips, in the part that is loaded whole
    assert!(run.loaded.contains(0, f.data), "the directories and their values are all loaded");
}

/// Small files of the same shape, whole set of loaded ranges checked: the plan loads exactly the complement of the held-back
/// strips, in either listing order, with and without child directories.
#[test]
fn the_ranges_a_plan_loads_are_exactly_the_complement_of_the_held_back_strips() {
    for (listing, subs) in [(Listing::Ascending, 0), (Listing::Descending, 0), (Listing::Ascending, 3), (Listing::Descending, 3)] {
        let f = StripFile::build(40_000, listing, subs, 40);
        let r = run(&f.bytes, 64 * KIB, 0);
        let kept = if f.first_listed == 0 { 0 } else { f.n - 1 };
        let mut held = Ranges::new();
        held.extend((0..f.n).filter(|&k| k != kept).map(|k| f.strip(k)));
        let mut expected = Ranges::new();
        expected.insert(0, f.bytes.len() as u64);
        let expected = expected.minus(&held);
        assert_eq!(r.plan, HeaderPlan::Ready, "{listing:?} {subs}");
        assert_eq!(r.loaded, expected, "{listing:?} with {subs} child directories");
        // and with every unloaded byte 0xFF the plan asks for the same ranges (it never looked at them)
        let ff = run(&f.bytes, 64 * KIB, 0xFF);
        assert_eq!((ff.plan, ff.loaded), (HeaderPlan::Ready, expected), "{listing:?} {subs}: the plan read a skipped byte");
    }
}

/// A million one-byte strips listed from the last in the file with no byte counts: each one's length is read off the next
/// offset (a sort, not a scan per strip), they are adjacent and so one hole, and the first listed strip is the one kept.
#[test]
fn a_million_strips_without_byte_counts_listed_backwards_are_one_hole() {
    let n = 1_000_000u64;
    let (len, data, run) = within(60, "the plan of a million strips without byte counts", move || {
        let mut t = Tiff::new(false, false);
        let listed_offsets = |data: u64| (0..n).rev().map(|k| data + k).collect::<Vec<u64>>();
        let entries = |data: u64| {
            let mut e = dng_ifd_entries(false, lcc_tiff::tags::photometric::CFA, &listed_offsets(data).iter().map(|&o| (o, 0)).collect::<Vec<_>>());
            e.retain(|e| e.tag != lcc_tiff::tags::STRIP_BYTE_COUNTS);
            e
        };
        let data = (8 + t.ifd_size(&entries(0))).div_ceil(16) * 16;
        t.write_ifd(&entries(data), 0);
        t.zero_to(data);
        let mut file = std::mem::take(&mut t.out);
        file.resize((data + n) as usize, 0x77);
        let run = run(&file, 64 * KIB, 0);
        (file.len() as u64, data, run)
    });
    assert_eq!(run.plan, HeaderPlan::Ready);
    // the first listed strip is the one at the highest offset: its byte is kept, the other 999,999 are held back
    assert_eq!(run.loaded.total(), len - (n - 1));
    assert!(run.loaded.contains(data + n - 1, data + n), "the first listed strip is read");
    assert!(!run.loaded.overlaps(data, data + n - 1), "the others are held back");
}
