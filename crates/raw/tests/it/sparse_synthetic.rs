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

// ---- the thresholds: what is read whole, what is held back, and the head that is kept -----------------------------------

/// An image whose strips hold fewer bytes than this in all is read whole; from this many on, the strip bytes past the first 64
/// KiB of the first strip are held back. (The contract the planner documents, not read from its constant: a changed
/// threshold is a changed contract, and this is where it shows.)
const BULK: u64 = 256 * KIB;
/// The head of the first strip that is kept: at least this much (a lossless-JPEG frame header or a compression header
/// fits), and well under the threshold above, or nothing would be held back of a strip just over it.
const HEAD_AT_LEAST: u64 = 64 * KIB;

const CFA: u16 = lcc_tiff::tags::photometric::CFA;
const LINEAR_RAW: u16 = lcc_tiff::tags::photometric::LINEAR_RAW;
const RGB: u16 = lcc_tiff::tags::photometric::RGB;

/// A DNG whose one image (photometric `photometric`) lists strips of `counts` bytes, in the order given, laid out in the
/// file in that order from [`DATA_AT`], 16 bytes apart. Returns the file and each strip's `(offset, count)`.
/// Where the first strip of [`dng_with_strips`] starts: past the 64 KiB the plan's first read loads.
const DATA_AT: u64 = 128 * KIB;

fn dng_with_strips(photometric: u16, counts: &[u64]) -> (Vec<u8>, Vec<(u64, u64)>) {
    let mut at = DATA_AT;
    let strips: Vec<(u64, u64)> = counts
        .iter()
        .map(|&c| {
            let s = (at, c);
            at += c + 16;
            s
        })
        .collect();
    let mut t = Tiff::new(false, false);
    t.write_ifd(&dng_ifd_entries(false, photometric, &strips), 0);
    t.zero_to(DATA_AT);
    let mut file = std::mem::take(&mut t.out);
    file.resize(at as usize - 16, 0xC3);
    (file, strips)
}

/// What a finished plan of a file with one raw image of `total` strip bytes in `strips` must have loaded: everything when
/// the image is under the threshold, else everything but the strip bytes held back (the first listed strip's past its kept
/// head, every other strip's whole).
fn assert_strips_read_or_held(file: &[u8], strips: &[(u64, u64)], run: &Run, what: &str) {
    let total: u64 = strips.iter().map(|s| s.1).sum();
    assert_eq!(run.plan, HeaderPlan::Ready, "{what}");
    if total < BULK {
        assert_eq!(run.loaded.total(), file.len() as u64, "{what}: {total} strip bytes are under the threshold: the file is read whole");
        return;
    }
    let (first, rest) = strips.split_first().expect("a strip");
    assert!(run.loaded.contains(first.0, first.0 + HEAD_AT_LEAST.min(first.1)), "{what}: the head of the first strip is kept");
    if first.1 > 2 * HEAD_AT_LEAST {
        assert!(!run.loaded.overlaps(first.0 + 2 * HEAD_AT_LEAST, first.0 + first.1), "{what}: the first strip past its head is held back");
    }
    for &(a, c) in rest {
        assert!(!run.loaded.overlaps(a, a + c), "{what}: strip at {a} is held back whole");
    }
    assert!(run.loaded.total() < file.len() as u64, "{what}: something is held back");
}

/// One strip of `BULK - 1`, `BULK` and `BULK + 1` bytes, in a CFA image and a linear one, in the header plan and in the
/// preview plan: read whole just under the threshold, held back from it on, with the first 64 KiB kept (C6a `<` to
/// `<=`, C6b the threshold raised, C6c the kept head dropped).
#[test]
fn one_strip_is_read_whole_under_the_threshold_and_held_back_from_it() {
    for photometric in [CFA, LINEAR_RAW] {
        for count in [BULK - 1, BULK, BULK + 1] {
            let (file, strips) = dng_with_strips(photometric, &[count]);
            for (name, run) in [("header", run(&file, 64 * KIB, 0)), ("preview", run_preview(&file, 64 * KIB, 0))] {
                assert_strips_read_or_held(&file, &strips, &run, &format!("photometric {photometric}, {count} bytes, {name} plan"));
            }
        }
    }
}

/// A preview reads the strips of every image that is not the raw one, so an RGB image over the threshold is loaded for a
/// preview plan and held back for a header plan.
#[test]
fn a_rendered_image_over_the_threshold_is_read_for_a_preview_and_held_back_for_a_header() {
    let (file, strips) = dng_with_strips(RGB, &[BULK + 1]);
    let header = run(&file, 64 * KIB, 0);
    assert_strips_read_or_held(&file, &strips, &header, "header plan");
    let preview = run_preview(&file, 64 * KIB, 0);
    assert_eq!(preview.plan, HeaderPlan::Ready);
    assert_eq!(preview.loaded.total(), file.len() as u64, "the preview plan reads the whole image");
}

/// The threshold is on the bytes of all of an image's strips together, and only the first listed strip keeps a head: two
/// strips of half the threshold are held back (the second whole), one byte less in all is read whole.
#[test]
fn the_threshold_counts_all_strips_of_an_image_and_only_the_first_listed_keeps_a_head() {
    for (counts, held) in
        [([BULK / 2, BULK / 2], true), ([BULK / 2, BULK / 2 - 1], false), ([BULK / 2 - 1, BULK / 2], false), ([BULK / 2 + 1, BULK / 2], true)]
    {
        let (file, strips) = dng_with_strips(CFA, &counts);
        let r = run(&file, 64 * KIB, 0);
        assert_strips_read_or_held(&file, &strips, &r, &format!("strips {counts:?}"));
        assert_eq!(r.loaded.total() < file.len() as u64, held, "strips {counts:?}");
    }
    // listed from the one at the higher offset: that one is the first listed, and the lower one is held back whole
    let (file, strips) = dng_with_strips(CFA, &[BULK, BULK]);
    let listed_backwards: Vec<(u64, u64)> = strips.iter().rev().copied().collect();
    let mut t = Tiff::new(false, false);
    t.write_ifd(&dng_ifd_entries(false, CFA, &listed_backwards), 0);
    t.zero_to(DATA_AT);
    let mut reversed = std::mem::take(&mut t.out);
    reversed.extend_from_slice(&file[DATA_AT as usize..]);
    let r = run(&reversed, 64 * KIB, 0);
    assert_strips_read_or_held(&reversed, &listed_backwards, &r, "listed from the highest offset");
    assert!(!r.loaded.overlaps(strips[0].0, strips[0].0 + strips[0].1), "the strip at the lowest offset is held back whole when it is listed second");
}

/// A Fujifilm RAF: the 160-byte header, then the raw container (a TIFF with the raw IFD's pointer in tag 0xf000), whose
/// raw IFD gives the CFA strip's offset (0xf007) and length (0xf008). Returns the file and where the strip starts.
fn raf_with_strip(strip: u64) -> (Vec<u8>, u64) {
    let mut c = Tiff::new(false, false);
    let entries0 = |raw: u64| vec![E::long(0xf000, &[raw as u32])];
    let raw_at = (8 + c.ifd_size(&entries0(0))).div_ceil(2) * 2;
    c.write_ifd(&entries0(raw_at), 0);
    let strip_rel = 128u64;
    let w = c.write_ifd(&[E::long(0xf007, &[strip_rel as u32]), E::long(0xf008, &[strip as u32])], 0);
    assert_eq!(w.at, raw_at);
    c.zero_to(strip_rel);
    let mut container = std::mem::take(&mut c.out);
    container.resize((strip_rel + strip) as usize, 0x6C);
    let mut file = b"FUJIFILMCCD-RAW 0201FF383501".to_vec();
    file.resize(160, 0);
    file[100..104].copy_from_slice(&160u32.to_be_bytes());
    file[104..108].copy_from_slice(&(container.len() as u32).to_be_bytes());
    file.extend_from_slice(&container);
    (file, 160 + strip_rel)
}

/// The RAF plan holds back the CFA strip from `BULK` bytes on (C6d `>=` to `>`), keeping its first 64 KiB; under it the
/// file is read whole.
#[test]
fn a_raf_strip_is_held_back_from_the_threshold_on() {
    for strip in [BULK - 1, BULK, BULK + 1] {
        let (file, at) = raf_with_strip(strip);
        let r = run(&file, 64 * KIB, 0);
        assert_eq!(r.plan, HeaderPlan::Ready, "{strip} bytes");
        if strip < BULK {
            assert_eq!(r.loaded.total(), file.len() as u64, "{strip} bytes: read whole");
        } else {
            assert!(r.loaded.contains(at, at + HEAD_AT_LEAST), "{strip} bytes: the compression header at the strip's start is kept");
            assert!(!r.loaded.overlaps(at + 2 * HEAD_AT_LEAST, at + strip), "{strip} bytes: the strip past its head is held back");
            assert!(r.loaded.total() < file.len() as u64);
        }
    }
}

/// A Panasonic RW2's raw data runs from its `RawDataOffset` to the end of the file, outside any TIFF image: held back past
/// its first 64 KiB however short (there is no bulk threshold on it), nothing held back of a tail that is no longer than
/// the head.
#[test]
fn an_rw2_tail_is_held_back_past_its_first_64_kib() {
    for tail in [HEAD_AT_LEAST - 1, HEAD_AT_LEAST, HEAD_AT_LEAST + 1, 4 * HEAD_AT_LEAST] {
        let mut t = Tiff::new(false, false);
        t.patch(2, &[0x55, 0]);
        t.write_ifd(&[E::long(0x0118, &[4096])], 0);
        t.zero_to(4096);
        let mut file = std::mem::take(&mut t.out);
        file.resize((4096 + tail) as usize, 0x3C);
        let r = run(&file, 64 * KIB, 0);
        assert_eq!(r.plan, HeaderPlan::Ready, "{tail} bytes");
        let held = tail.saturating_sub(HEAD_AT_LEAST);
        assert_eq!(r.loaded.total(), file.len() as u64 - held, "an RW2 tail of {tail} bytes: {held} held back");
    }
}
