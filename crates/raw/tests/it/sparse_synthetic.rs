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

// ---- agreement with the reader: the planner walks the directories lcc_tiff reads, and drops the entries it drops ---------

use lcc_raw::sparse::{Structure, tiff_structure};
use lcc_tiff::tags as t;

/// A file and what its author knows a walk of it covers and a reader reads of it.
struct Fixture {
    name: String,
    file: Vec<u8>,
    /// What a complete walk of the directories covers.
    expected: Ranges,
    /// The same as the pieces it was written in (each table, each out-of-line value), which neighbouring pieces merge in `expected`.
    pieces: Vec<(u64, u64)>,
    /// The offsets of the directories the reader visits.
    visited: Vec<u64>,
    /// Tags of entries the reader drops (each appears once in the file).
    dropped: Vec<u16>,
}

impl Fixture {
    fn of(name: impl Into<String>, t: Tiff, dropped: &[u16]) -> Fixture {
        Fixture {
            name: name.into(),
            expected: t.expected(),
            pieces: t.covered.clone(),
            visited: t.visited.clone(),
            file: t.out,
            dropped: dropped.to_vec(),
        }
    }
}

fn all_loaded(file: &[u8]) -> Ranges {
    let mut r = Ranges::new();
    r.insert(0, file.len() as u64);
    r
}

/// A DNG-like file: IFD0 with `SubIFDs` (two raw images), an Exif directory (with an Interop directory under it), a GPS
/// directory, a second directory in the chain, entries the reader drops (an unknown type, a count whose size overflows or
/// passes the file's end, values past the file), and a directory only an unknown tag points at (which the reader never
/// visits). In `big` BigTIFF form, in `be` byte order.
fn family(big: bool, be: bool) -> Fixture {
    let mut t = Tiff::new(big, be);
    // 64 bytes of sample data right after the header, which every image's one strip is
    t.append(&[0x3C; 64]);
    let strips = [(8u64, 64u64)];
    let interop = t.write_ifd(&[E::ascii(1, "R98")], 0).at;
    let exif = t
        .write_ifd(
            &[
                E::bytes(t::EXPOSURE_TIME, RATIONAL, [1u32.to_be_bytes(), 250u32.to_be_bytes()].concat()),
                E::ascii(t::DATE_TIME_ORIGINAL, "2026:12:08 12:00:00"),
                E::pointer(big, t::INTEROP_IFD, &[interop]),
            ],
            0,
        )
        .at;
    let gps = t.write_ifd(&[E::bytes(0, BYTE, vec![2, 3, 0, 0]), E::ascii(1, "N"), E::ascii(2, "a latitude, as text")], 0).at;
    let image = |t: &mut Tiff, photometric| t.write_ifd(&dng_ifd_entries(big, photometric, &strips), 0).at;
    let (sub1, sub2) = (image(&mut t, CFA), image(&mut t, LINEAR_RAW));
    // a directory only an unknown tag points at: not read
    let unvisited = t.write_ifd_unvisited(&[E::ascii(t::MAKE, "never read: an unreferenced directory")], 0).at;
    let ifd1 = t.write_ifd(&[E::ascii(t::MODEL, "the second directory of the chain, with a value out of line")], 0).at;
    let past_the_file = t.len() + 10_000;
    let bad_count = if big { E::raw(60_001, RATIONAL, 1 << 61, 100) } else { E::raw(60_001, DOUBLE, u64::from(u32::MAX), 100) };
    let ifd0 = t.write_ifd(
        &[
            E::ascii(t::MAKE, "A Make that is long enough to be out of line"),
            E::ascii(t::MODEL, "A Model"),
            E::pointer(big, t::SUB_IFDS, &[sub1, sub2]),
            E::pointer(big, t::EXIF_IFD, &[exif]),
            E::pointer(big, t::GPS_IFD, &[gps]),
            E::bytes(t::DNG_VERSION, BYTE, vec![1, 4, 0, 0]),
            E::raw(60_000, 99, 1, 0),
            bad_count,
            E::raw(60_002, LONG, 4, past_the_file),
            E::pointer(big, 0xf000, &[unvisited]),
        ],
        ifd1,
    );
    t.set_first(ifd0.at);
    Fixture::of(format!("family big={big} be={be}"), t, &[60_000, 60_001, 60_002])
}

/// Pointers a reader reads differently from the obvious: an Exif pointer with a second value (only the first is followed), a
/// `SubIFDs` list of signed values whose second is negative (the reader stops there), a GPS pointer typed as a rational (not
/// a whole number: no directory), an Interop pointer to the directory that holds it (a loop), and a pointer under an unknown
/// tag. The directories none of them leads the reader to are not visited, and the walk does not cover them.
fn odd_pointers(big: bool) -> Fixture {
    let mut t = Tiff::new(big, false);
    let leaf = |t: &mut Tiff, text: &str, visited: bool| {
        let e = [E::ascii(t::MAKE, text)];
        if visited { t.write_ifd(&e, 0).at } else { t.write_ifd_unvisited(&e, 0).at }
    };
    let first = leaf(&mut t, "first value of the Exif pointer: read", true);
    let second = leaf(&mut t, "second value of the Exif pointer: not read", false);
    let third = leaf(&mut t, "the SubIFDs value before the negative one: read", true);
    let fourth = leaf(&mut t, "the SubIFDs value after the negative one: not read", false);
    let fifth = leaf(&mut t, "under an unknown tag: not read", false);
    t.pad_even();
    let ifd0_at = t.len();
    let signed: Vec<u8> = if big {
        [third, u64::MAX, fourth].iter().flat_map(|v| v.to_le_bytes()).collect()
    } else {
        [third as u32, u32::MAX, fourth as u32].iter().flat_map(|v| v.to_le_bytes()).collect()
    };
    let rational = [(first as u32).to_le_bytes(), 1u32.to_le_bytes()].concat();
    let ifd0 = t.write_ifd(
        &[
            E::pointer(big, t::SUB_IFDS, &[]).typed(if big { 17 } else { 9 }).with_bytes(signed, 3),
            E::pointer(big, t::EXIF_IFD, &[first, second]),
            E::bytes(t::GPS_IFD, RATIONAL, rational).counting(1),
            E::pointer(big, t::INTEROP_IFD, &[ifd0_at]),
            E::pointer(big, 0xf000, &[fifth]),
        ],
        0,
    );
    assert_eq!(ifd0.at, ifd0_at);
    t.set_first(ifd0.at);
    Fixture::of(format!("odd pointers big={big}"), t, &[])
}

/// One directory named by three pointers (two `SubIFDs` values and the Exif pointer): the reader reads it three times, the
/// walk once; the bytes they cover are the same.
fn shared_child(big: bool) -> Fixture {
    let mut t = Tiff::new(big, true);
    let child = t.write_ifd(&[E::ascii(t::MAKE, "a child named three times")], 0).at;
    let ifd0 = t.write_ifd(&[E::pointer(big, t::SUB_IFDS, &[child, child]), E::pointer(big, t::EXIF_IFD, &[child])], 0);
    t.set_first(ifd0.at);
    let mut f = Fixture::of(format!("shared child big={big}"), t, &[]);
    f.visited.dedup();
    f
}

/// A directory that declares 100 entries and holds 3 before the file ends: the reader reads the 3 and no next-directory
/// pointer (it follows only a directory it read whole), so the walk covers the table up to the third entry and nothing after.
fn truncated_directory(big: bool) -> Fixture {
    let mut t = Tiff::new(big, false);
    let w = t.write_ifd(&[E::short(t::IMAGE_WIDTH, &[4]), E::short(t::IMAGE_LENGTH, &[4]), E::short(t::COMPRESSION, &[1])], 0);
    let (head, entry) = if big { (8u64, 20u64) } else { (2, 12) };
    let count = if big { t.u64(100).to_vec() } else { t.u16(100).to_vec() };
    t.patch(w.at, &count);
    let end = w.at + head + 3 * entry;
    t.out.truncate(end as usize);
    let mut f = Fixture::of(format!("truncated directory big={big}"), t, &[]);
    let mut expected = Ranges::new();
    expected.extend([(0, if big { 16 } else { 8 }), (w.at, end)]);
    f.pieces = expected.spans().to_vec();
    f.expected = expected;
    f
}

/// Every fixture of the agreement tests.
fn fixtures() -> Vec<Fixture> {
    let mut v = Vec::new();
    for big in [false, true] {
        for be in [false, true] {
            v.push(family(big, be));
        }
        v.push(odd_pointers(big));
        v.push(shared_child(big));
        v.push(truncated_directory(big));
    }
    v
}

/// The directories and out-of-line values the reader reads are the ones the walk covers, and the entries it drops are
/// dropped: the walk's covered bytes equal what the fixture's author says, and the reader visits exactly the directories the
/// author says (nothing behind a pointer it does not follow) and keeps none of the entries it drops.
#[test]
fn the_walk_covers_what_the_reader_reads_and_drops_what_it_drops() {
    for f in fixtures() {
        let tiff = lcc_tiff::Tiff::parse(&f.file).unwrap_or_else(|e| panic!("{}: the reader refuses it: {e}", f.name));
        let mut read: Vec<u64> = tiff.all_ifds().iter().map(|i| i.offset).collect();
        read.sort_unstable();
        read.dedup();
        let mut visited = f.visited.clone();
        visited.sort_unstable();
        assert_eq!(read, visited, "{}: the directories the reader visits", f.name);
        for tag in &f.dropped {
            assert!(tiff.all_ifds().iter().all(|i| !i.contains(*tag)), "{}: the reader keeps the entry {tag} it should drop", f.name);
        }
        match tiff_structure(&f.file, &all_loaded(&f.file)) {
            Structure::Loaded(covered) => assert_eq!(covered, f.expected, "{}: what the walk covers", f.name),
            other => panic!("{}: {other:?}", f.name),
        }
        // with nothing but the first 16 bytes loaded the walk asks for more, never for what is loaded
        let mut head = Ranges::new();
        head.insert(0, 16);
        assert!(matches!(tiff_structure(&f.file, &head), Structure::Need(r) if !r.overlaps(0, 16)), "{}", f.name);
    }
}

/// The structure is loaded only when all of it is: take away any one range the walk covers (a table, or a value no strip or
/// directory depends on, as a maker note's bytes are) and the answer is that range, wanted, never Loaded.
#[test]
fn the_structure_is_loaded_only_when_every_covered_byte_is() {
    for f in fixtures() {
        for &(a, b) in &f.pieces {
            let mut loaded = Ranges::new();
            loaded.insert(0, f.file.len() as u64);
            let loaded = loaded.minus(&{
                let mut gone = Ranges::new();
                gone.insert(a, b);
                gone
            });
            match tiff_structure(&f.file, &loaded) {
                Structure::Need(r) => assert!(r.overlaps(a, b), "{}: without {a}..{b} the walk asks for {:?}", f.name, r.spans()),
                // (the header itself, or what only a directory of the removed part leads to, is not a failure of this rule)
                Structure::Refused(_) | Structure::NotTiff => {}
                Structure::Loaded(_) => panic!("{}: the structure is loaded without {a}..{b}", f.name),
            }
        }
    }
}

/// A tiny DNG (its one strip is 64 bytes) whose first directory has `entry` besides the tags of the image, and a leaf
/// directory after the header's sample data for pointers that should find one. Returns the file and the leaf's offset.
fn tiny_dng_with(big: bool, entry: impl FnOnce(u64) -> E) -> (Vec<u8>, u64) {
    let mut t = Tiff::new(big, false);
    t.append(&[0x3C; 64]);
    let leaf = t.write_ifd(&[E::ascii(t::MAKE, "a leaf")], 0).at;
    let mut entries = dng_ifd_entries(big, CFA, &[(8, 64)]);
    entries.push(entry(leaf));
    entries.sort_by_key(|e| e.tag);
    let w = t.write_ifd(&entries, 0);
    t.set_first(w.at);
    (t.out, leaf)
}

/// A pointer to a child directory that the reader drops as unreadable is a directory the plan does not take as unread: the
/// plan is the whole file. (The entry is dropped by the reader, and the same defect in an entry that is not a pointer to a
/// directory changes nothing: the plan goes on, as it does for any entry the reader drops.)
#[test]
fn a_child_pointer_the_reader_drops_is_refused_not_skipped() {
    for big in [false, true] {
        for tag in lcc_tiff::CHILD_IFD_TAGS {
            let defects: Vec<(&str, Box<dyn Fn(u64) -> E>)> = vec![
                ("an unknown type", Box::new(move |leaf| E::pointer(big, tag, &[leaf]).typed(99).dropped())),
                ("values past the end of the file", Box::new(|_| E::raw(tag, LONG, 4, 1 << 30))),
                (
                    "a count whose size overflows",
                    Box::new(move |_| if big { E::raw(tag, LONG8, 1 << 61, 8) } else { E::raw(tag, DOUBLE, u64::from(u32::MAX), 8) }),
                ),
            ];
            for (what, make) in defects {
                let (file, _) = tiny_dng_with(big, make);
                let tiff = lcc_tiff::Tiff::parse(&file).expect("the reader reads the rest");
                assert!(!tiff.ifds[0].contains(tag), "big={big} tag {tag} with {what}: the reader drops the entry");
                let plan = run(&file, file.len() as u64, 0).plan;
                assert!(matches!(plan, HeaderPlan::Whole(_)), "big={big} tag {tag} with {what}: {plan:?}");
            }
        }
        // the same defects in an entry that points at nothing: the plan goes on
        let (file, _) = tiny_dng_with(big, |_| E::raw(60_000, 99, 1, 0));
        assert_eq!(run(&file, file.len() as u64, 0).plan, HeaderPlan::Ready, "big={big}: an unknown type under a private tag");
        // and a readable pointer is followed, not refused
        let (file, leaf) = tiny_dng_with(big, |leaf| E::pointer(big, t::SUB_IFDS, &[leaf]));
        assert_eq!(run(&file, file.len() as u64, 0).plan, HeaderPlan::Ready, "big={big}");
        assert_eq!(lcc_tiff::Tiff::parse(&file).expect("reads").ifds[0].sub_ifds.iter().map(|i| i.offset).collect::<Vec<_>>(), vec![leaf]);
    }
}

/// A directory the file ends inside of (its count, or its entry table, past the end) is one the reader fails: the plan
/// does not carry on past it as if the structure were known, where it used to skip it. A directory that is empty the reader
/// skips, and the plan skips it too.
#[test]
fn a_directory_that_ends_inside_its_entry_table_is_refused() {
    for big in [false, true] {
        for (what, refused) in [("its count is the file's last byte", true), ("room for no entry after its count", true), ("it is empty", false)] {
            let mut t = Tiff::new(big, false);
            t.append(&[0x3C; 64]);
            // the pointer is patched below to a position past which the file ends
            let mut entries = dng_ifd_entries(big, CFA, &[(8, 64)]);
            entries.push(E::pointer(big, t::SUB_IFDS, &[0]));
            entries.sort_by_key(|e| e.tag);
            let w = t.write_ifd(&entries, 0);
            t.set_first(w.at);
            let target = t.len();
            match what {
                "its count is the file's last byte" => t.out.push(1),
                "room for no entry after its count" => {
                    t.out.extend_from_slice(&if big { 3u64.to_le_bytes().to_vec() } else { 3u16.to_le_bytes().to_vec() });
                    t.out.extend_from_slice(&[0; 3]);
                }
                _ => t.out.extend_from_slice(&if big { 0u64.to_le_bytes().to_vec() } else { 0u16.to_le_bytes().to_vec() }),
            }
            let pointer_at = w.value_at(t::SUB_IFDS);
            let pointer = t.offset_bytes(target);
            t.patch(pointer_at, &pointer);
            let file = t.out;
            let parsed = lcc_tiff::Tiff::parse(&file).expect("the reader reads the first directory and drops what it cannot read");
            assert!(parsed.ifds[0].sub_ifds.is_empty(), "big={big}, {what}: the reader reads no child");
            let plan = run(&file, file.len() as u64, 0).plan;
            if refused {
                assert!(matches!(plan, HeaderPlan::Whole(_)), "big={big}, {what}: {plan:?}");
            } else {
                assert_eq!(plan, HeaderPlan::Ready, "big={big}, {what}");
            }
        }
    }
}

/// Where a pointer into the end of the file lands, at, below and above the file's length: the reader drops a directory that
/// is not wholly there (`parse` of a pointer at the end fails to read a count; one byte before it reads half of one), and the
/// plan is Ready for the first and past it, the whole file for the last byte (a count it cannot read is not a structure it
/// knows). A child pointer (each tag of `CHILD_IFD_TAGS`), the chain's next pointer and the header's own first pointer.
#[test]
fn a_pointer_at_the_end_of_the_file_is_no_directory_a_pointer_before_it_is_refused() {
    for big in [false, true] {
        let head = if big { 8u64 } else { 2 };
        let entry = if big { 20u64 } else { 12 };
        // child pointers and the next pointer: the file is IFD0 and then one more byte, and the pointer names that byte (the
        // file's last), the end of the file, or past it
        let build = |what: &str, tag: Option<u16>, target: &dyn Fn(u64) -> u64| -> Vec<u8> {
            let mut t = Tiff::new(big, false);
            t.append(&[0x3C; 64]);
            let mut entries = dng_ifd_entries(big, CFA, &[(8, 64)]);
            if let Some(tag) = tag {
                entries.push(E::pointer(big, tag, &[0]));
            }
            entries.sort_by_key(|e| e.tag);
            let w = t.write_ifd(&entries, 0);
            t.set_first(w.at);
            t.out.push(0);
            let end = t.len();
            let at = match tag {
                Some(tag) => w.value_at(tag),
                None => w.at + head + entry * entries.len() as u64,
            };
            let pointer = t.offset_bytes(target(end));
            t.patch(at, &pointer);
            let file = t.out;
            lcc_tiff::Tiff::parse(&file).unwrap_or_else(|e| panic!("big={big} {what}: the reader reads the first directory: {e}"));
            file
        };
        let pointers: Vec<(String, Option<u16>)> = lcc_tiff::CHILD_IFD_TAGS
            .iter()
            .map(|&t| (format!("the child pointer {t}"), Some(t)))
            .chain([("the chain's next pointer".to_string(), None)])
            .collect();
        for (what, tag) in pointers {
            let what = format!("big={big}, {what}");
            for (name, target, ready) in [
                ("the file's last byte", (|end| end - 1) as fn(u64) -> u64, false),
                ("the end of the file", |end| end, true),
                ("past the end of the file", |end| end + 1, true),
            ] {
                let file = build(&what, tag, &target);
                let plan = run(&file, file.len() as u64, 0).plan;
                if ready {
                    assert_eq!(plan, HeaderPlan::Ready, "{what} at {name}");
                } else {
                    assert!(matches!(plan, HeaderPlan::Whole(_)), "{what} at {name}: {plan:?}");
                }
            }
        }
        // the header's first pointer is the one that reaches the walk unchecked: at the end of the file the reader finds no
        // directory (the file is no TIFF to it) and the walk has none to read, one byte before it half of one
        let (mut file, _) = tiny_dng_with(big, |_| E::raw(60_000, 99, 1, 0));
        file.push(0);
        let end = file.len() as u64;
        for (name, first, structure_ok) in [("the last byte", end - 1, false), ("the end", end, true), ("past the end", end + 1, true)] {
            let mut f = file.clone();
            let at = if big { 8 } else { 4 };
            let b = if big { end_bytes(first, true) } else { end_bytes(first, false) };
            f[at..at + b.len()].copy_from_slice(&b);
            assert!(lcc_tiff::Tiff::parse(&f).is_err(), "big={big}, first pointer at {name}: the premise: no first directory, no TIFF");
            let found = tiff_structure(&f, &all_loaded(&f));
            if structure_ok {
                assert!(matches!(found, Structure::Loaded(_)), "big={big}, first pointer at {name}: {found:?}");
            } else {
                assert!(matches!(found, Structure::Refused(_)), "big={big}, first pointer at {name}: {found:?}");
            }
            assert!(
                matches!(run(&f, f.len() as u64, 0).plan, HeaderPlan::Whole(_)),
                "big={big}, first pointer at {name}: a file with no first directory is read whole"
            );
        }
    }
}

/// `v` as an offset field of a classic (4 bytes) or BigTIFF (8) file, little-endian.
fn end_bytes(v: u64, big: bool) -> Vec<u8> {
    if big { v.to_le_bytes().to_vec() } else { (v as u32).to_le_bytes().to_vec() }
}

/// A directory that declares more entries than the reader reads (its cap) is read for those, and no next-directory pointer: the
/// reader takes that pointer only after every declared entry, so a pointer found where the 8193rd entry's bytes lie names no
/// directory. The plan agrees at the cap and on both sides of it: with 8191 and 8192 entries the next pointer is followed (the
/// directory it names lies in the raw image's strip, a hole: the file is read whole), with 8193 or 8210 it is not (Ready, the
/// reader visiting IFD0 only).
#[test]
fn a_directory_past_the_entry_cap_has_no_next_pointer() {
    let cap = lcc_tiff::DEFAULT_MAX_ENTRIES;
    let strip = 600 * KIB;
    let pointed = DATA_AT + 100 * KIB;
    for declared in [cap - 1, cap, cap + 1, cap + 18] {
        let mut entries = dng_ifd_entries(false, CFA, &[(DATA_AT, strip)]);
        let mut filler = 0xd000u16;
        while entries.len() < declared.min(cap) {
            entries.push(E::short(filler, &[1]));
            filler += 1;
        }
        // past the cap: the first four bytes of the entry after the last one read (a tag and a type) are the pointer's value
        let next = if declared > cap {
            entries.push(E::raw((pointed & 0xffff) as u16, (pointed >> 16) as u16, 1, 0));
            while entries.len() < declared {
                entries.push(E::short(filler, &[1]));
                filler += 1;
            }
            0
        } else {
            pointed
        };
        let mut t = Tiff::new(false, false);
        let w = t.write_ifd(&entries, next);
        t.set_first(w.at);
        assert!(t.len() < pointed, "{declared}: the directories end before the one the pointer names");
        t.zero_to(pointed);
        t.write_ifd(&[E::ascii(t::MAKE, "a directory in the raw image's strip")], 0);
        let mut file = std::mem::take(&mut t.out);
        file.resize((DATA_AT + strip) as usize, 0x5A);
        let reader = lcc_tiff::Tiff::parse(&file).expect("the reader reads it");
        let visited: Vec<u64> = reader.all_ifds().iter().map(|i| i.offset).collect();
        let plan = run(&file, 64 * KIB, 0).plan;
        if declared > cap {
            assert_eq!(visited, vec![w.at], "{declared} entries: the reader takes no next pointer");
            assert_eq!(plan, HeaderPlan::Ready, "{declared} entries: nor does the plan");
            assert!(matches!(tiff_structure(&file, &all_loaded(&file)), Structure::Loaded(_)), "{declared}");
        } else {
            assert_eq!(visited, vec![w.at, pointed], "{declared} entries: the reader follows the next pointer");
            assert_eq!(plan, HeaderPlan::Whole("metadata inside sample data"), "{declared} entries: as does the plan");
        }
    }
}

/// A DNG-like file whose first directory has a pointer of 0 under `tag` (one of `CHILD_IFD_TAGS`) and a 600 KiB raw strip at
/// `strip_at` (held back from 64 KiB into it). The reader follows the 0 as it follows any pointer: it parses a directory at
/// the start of the file, its entry count the header's first two bytes ("II": 18,761, so the 8,192 the reader keeps) and its
/// entries the next 98 KiB of the file. From 2 KiB on the file is laid out as a table of such entries, each with a tag of its
/// own, so that what the pseudo-directory holds depends on every byte of it.
fn zero_pointer_file(tag: u16, strip_at: u64) -> Vec<u8> {
    let mut t = Tiff::new(false, false);
    let mut entries = dng_ifd_entries(false, CFA, &[(strip_at, 600 * KIB)]);
    entries.push(E::pointer(false, tag, &[0]));
    entries.sort_by_key(|e| e.tag);
    let w = t.write_ifd(&entries, 0);
    t.set_first(w.at);
    assert!(t.len() < 2048, "the real directories end before the table of entries");
    t.zero_to(strip_at);
    let mut file = std::mem::take(&mut t.out);
    file.resize((strip_at + 600 * KIB) as usize, 0);
    for i in 0..lcc_tiff::DEFAULT_MAX_ENTRIES {
        let pos = 2 + 12 * i;
        if pos < 2048 || pos + 12 > file.len() {
            continue;
        }
        // (SHORT, count 1, a value of its own)
        let e =
            [(0xb000 + i as u16).to_le_bytes().to_vec(), 3u16.to_le_bytes().to_vec(), 1u32.to_le_bytes().to_vec(), (i as u32).to_le_bytes().to_vec()]
                .concat();
        file[pos..pos + 12].copy_from_slice(&e);
    }
    file
}

/// A child pointer of 0 is a directory the reader reads, at the start of the file (its table as long as 98 KiB, its entries'
/// values wherever they point): the walk follows it too (it used to skip it), so what the plan calls Ready was all read where
/// the reader reads it. With the raw image's strip after that table the plan loads it and a buffer parses as the file does; with
/// the held-back strip inside it the plan is the whole file; the chain's next pointer of 0 and a first-directory offset of 0
/// end the chain, as they do for the reader.
#[test]
fn a_zero_child_pointer_is_a_directory_at_the_header_for_the_reader_and_for_the_plan() {
    let debug_of = |bytes: &[u8]| format!("{:?}", lcc_tiff::Tiff::parse(bytes).expect("the reader reads it").all_ifds());
    for tag in lcc_tiff::CHILD_IFD_TAGS {
        let name = format!("a pointer of 0 under tag {tag}");
        // the table of the pseudo-directory ends before the held-back strip
        let file = zero_pointer_file(tag, 200 * KIB);
        let tiff = lcc_tiff::Tiff::parse(&file).expect("the reader reads it");
        assert!(tiff.all_ifds().iter().any(|i| i.offset == 0 && i.entries.len() > 5000), "{name}: the premise: the reader parses a directory at 0");
        let whole = debug_of(&file);
        for fill in [0u8, 0xFF] {
            let r = run(&file, 64 * KIB, fill);
            assert_eq!(r.plan, HeaderPlan::Ready, "{name}, fill {fill:#x}");
            assert!(r.loaded.contains(0, 2 + 12 * lcc_tiff::DEFAULT_MAX_ENTRIES as u64), "{name}: the pseudo-directory's table is loaded");
            assert!(r.loaded.total() < file.len() as u64, "{name}: the strip is still held back");
            assert_eq!(debug_of(&r.buf), whole, "{name}, fill {fill:#x}: the buffer parses as the file does");
        }
        assert!(
            matches!(tiff_structure(&file, &all_loaded(&file)), Structure::Loaded(c) if c.contains(0, 2 + 12 * lcc_tiff::DEFAULT_MAX_ENTRIES as u64))
        );
        // the strip inside the table: the plan can't leave out bytes the reader reads
        let cut = zero_pointer_file(tag, 4096);
        assert!(lcc_tiff::Tiff::parse(&cut).expect("the reader reads it").all_ifds().iter().any(|i| i.offset == 0), "{name}");
        assert_eq!(run(&cut, 64 * KIB, 0).plan, HeaderPlan::Whole("metadata inside sample data"), "{name}, the strip inside the table");
        // the same file with the pointer at a real directory has no such table to read: held back as before
        let (leaf, _) = tiny_dng_with(false, |leaf| E::pointer(false, tag, &[leaf]));
        assert_eq!(run(&leaf, leaf.len() as u64, 0).plan, HeaderPlan::Ready, "{name}: a pointer to a directory is read as before");
    }
    // the chain ends at a next pointer of 0 and a first pointer of 0 starts no chain: the reader reads one directory and none
    let (mut file, _) = tiny_dng_with(false, |_| E::raw(60_000, 99, 1, 0));
    assert_eq!(lcc_tiff::Tiff::parse(&file).expect("reads").all_ifds().len(), 1, "the premise");
    assert_eq!(run(&file, file.len() as u64, 0).plan, HeaderPlan::Ready);
    file[4..8].fill(0);
    assert!(lcc_tiff::Tiff::parse(&file).is_err(), "a first directory at 0 is none to the reader");
    assert!(
        matches!(tiff_structure(&file, &all_loaded(&file)), Structure::Loaded(c) if !c.overlaps(8, file.len() as u64)),
        "nor is it one to the walk"
    );
}

/// What an ordinary raw's chain of directories ends with, or what a stale pointer in it names (the junk a real file's last
/// directory or an Exif pointer may carry).
#[derive(Clone, Copy, Debug)]
enum Junk {
    /// Nothing: the chain ends (a next pointer of 0) and there is no child pointer.
    None,
    /// A next pointer to the last byte of the file: no count to read there.
    NextAtLastByte,
    /// A next pointer 5 bytes before the end of the file, over zeros: an empty directory.
    NextOverZeros,
    /// A next pointer 5 bytes before the end of the file, over bytes that are not zero (a count the file cannot hold).
    NextOverGarbage,
    /// A next pointer into the middle of the raw strip (a stale offset).
    NextIntoTheStrip,
    /// An Exif pointer into the middle of the raw strip.
    ExifIntoTheStrip,
}

/// A raw of one of the TIFF-structured layouts the planner holds back strips of (a DNG, a CR2 by its `CR` header, a Sony ARW
/// by its Make, a Panasonic RW2 by its magic and `RawDataOffset`), a 600 KiB strip (the hole) at 128 KiB, and the `junk`.
fn ordinary_layout(shape: &str, junk: Junk) -> Vec<u8> {
    let (strip_at, strip) = (128 * KIB, 600 * KIB);
    let len = strip_at + strip;
    let mut t = Tiff::new(false, false);
    let mut entries = match shape {
        "RW2" => vec![E::long(0x0118, &[strip_at as u32])],
        _ => dng_ifd_entries(false, CFA, &[(strip_at, strip)]),
    };
    match shape {
        "CR2" => {
            entries.retain(|e| e.tag != t::DNG_VERSION);
            // the CR2 header: `CR`, its version, and the raw directory's offset, 8 bytes after the TIFF header's
            t.append(&[b'C', b'R', 2, 0, 0, 0, 0, 0]);
        }
        "ARW" => {
            entries.retain(|e| e.tag != t::DNG_VERSION);
            entries.push(E::ascii(t::MAKE, "SONY"));
        }
        "RW2" => t.patch(2, &[0x55, 0]),
        _ => {}
    }
    let next = match junk {
        Junk::NextAtLastByte => len - 1,
        Junk::NextOverZeros | Junk::NextOverGarbage => len - 5,
        Junk::NextIntoTheStrip => strip_at + 10 * KIB,
        _ => 0,
    };
    if matches!(junk, Junk::ExifIntoTheStrip) {
        entries.push(E::pointer(false, t::EXIF_IFD, &[strip_at + 10 * KIB]));
    }
    entries.sort_by_key(|e| e.tag);
    let w = t.write_ifd(&entries, next);
    t.set_first(w.at);
    t.zero_to(strip_at);
    let mut file = std::mem::take(&mut t.out);
    file.resize(len as usize, if matches!(junk, Junk::NextOverGarbage | Junk::NextIntoTheStrip | Junk::ExifIntoTheStrip) { 0x3C } else { 0 });
    file
}

/// The planner's two fail-closed answers that used to be tolerated (a directory the reader cannot read: its count or first entry
/// do not fit; a CR3 raw track whose coding descriptor cannot be read) over files shaped like the ordinary layouts, so what an
/// ordinary file gets is pinned: the plan holds the raw strip back and is Ready for every layout when the chain just ends; a
/// pointer that names a directory the file cannot hold, or bytes inside the strip the reader parses as a directory, is the
/// whole file; one that names an empty directory is nothing to the reader and nothing to the plan.
///
/// Whether real files carry such pointers, or a CR3 raw track without a readable `CMP1`, is not known: this repository has no
/// corpus of its own. The nightly corpus run (`sparse_corpus`) is where an ordinary file read whole for one of these reasons would
/// show; the behaviour here is the safe direction (over-reading) and is not weakened.
#[test]
fn ordinary_layouts_stay_planned_in_part_and_junk_pointers_are_planned_whole() {
    use Junk::*;
    let cases: [(Junk, HeaderPlan); 6] = [
        (None, HeaderPlan::Ready),
        (NextAtLastByte, HeaderPlan::Whole("a directory that ends inside its entry table")),
        (NextOverZeros, HeaderPlan::Ready),
        (NextOverGarbage, HeaderPlan::Whole("a directory that ends inside its entry table")),
        (NextIntoTheStrip, HeaderPlan::Whole("metadata inside sample data")),
        (ExifIntoTheStrip, HeaderPlan::Whole("metadata inside sample data")),
    ];
    for (shape, format) in [("DNG", RawFormat::Dng), ("CR2", RawFormat::Cr2), ("ARW", RawFormat::Arw), ("RW2", RawFormat::Rw2)] {
        for (junk, expected) in &cases {
            let file = ordinary_layout(shape, *junk);
            assert_eq!(lcc_raw::probe(&file), Some(format), "the premise: {shape} with {junk:?} is a {format:?}");
            let reader = lcc_tiff::Tiff::parse(&file).unwrap_or_else(|e| panic!("{shape} {junk:?}: the reader reads it: {e}"));
            assert!(!reader.ifds.is_empty(), "{shape} {junk:?}");
            for (name, plan_fn) in [("header", run as fn(&[u8], u64, u8) -> Run), ("preview", run_preview)] {
                let r = plan_fn(&file, 64 * KIB, 0);
                assert_eq!(&r.plan, expected, "{shape} with {junk:?}, {name} plan");
                if *expected == HeaderPlan::Ready {
                    assert!(r.loaded.total() < file.len() as u64 - 400 * KIB, "{shape} with {junk:?}, {name} plan: the strip is held back");
                }
            }
        }
    }
}

/// A Nikon (version 3) maker note stating a sensor window (`CropHiSpeed`, 0x001b, seven shorts) whose values are not in the
/// note: the entry's offset, relative to the note's TIFF header 10 bytes in, is `rel`. 36 bytes.
fn nikon_note_with_distant_window(rel: u32) -> Vec<u8> {
    let le32 = |v: u32| v.to_le_bytes().to_vec();
    [
        b"Nikon\0\x02\x10\0\0".to_vec(),
        b"II*\0".to_vec(),
        le32(8),
        1u16.to_le_bytes().to_vec(),
        [0x001bu16.to_le_bytes().to_vec(), 3u16.to_le_bytes().to_vec(), le32(7), le32(rel)].concat(),
        le32(0),
    ]
    .concat()
}

/// What reading a maker note looks at is part of the structure: a note whose directory points at values outside the note's
/// own bytes (here Nikon's sensor window, 14 bytes 1.5 MiB into the file) is not `Loaded` until those are, and the walk then
/// asks for them. (The walk covers the note as one value; the directory inside it is what the maker-note parser opens, and its
/// offsets are the note's own.)
#[test]
fn the_structure_includes_the_values_a_maker_notes_directory_points_at() {
    let value_at = 3 * 512 * KIB;
    let mut t = Tiff::new(false, false);
    let exif = t.write_ifd(&[E::bytes(t::MAKER_NOTE, 7, nikon_note_with_distant_window(0))], 0);
    let note_at = exif.value_at(t::MAKER_NOTE);
    t.patch(note_at, &nikon_note_with_distant_window((value_at - (note_at + 10)) as u32));
    let ifd0 = t.write_ifd(&[E::ascii(t::MAKE, "NIKON CORPORATION"), E::pointer(false, t::EXIF_IFD, &[exif.at])], 0);
    t.set_first(ifd0.at);
    t.zero_to(value_at);
    let mut file = std::mem::take(&mut t.out);
    file.extend([3u16, 100, 80, 8, 4, 36, 0].iter().flat_map(|v| v.to_le_bytes()));
    file.resize(file.len() + 4 * KIB as usize, 0);
    let window = lcc_raw::sensor_window(&file, [8, 4]);
    assert!(window.is_some_and(|w| w.sensor == [100, 80] && w.origin == [36, 0]), "the premise: the file states a window: {window:?}");
    let value = (value_at, value_at + 14);
    match tiff_structure(&file, &all_loaded(&file)) {
        Structure::Loaded(covered) => assert!(covered.contains(value.0, value.1), "the note's value is among what the structure covers"),
        other => panic!("{other:?}"),
    }
    // everything but the value loaded: the walk asks for it, and does not say Loaded
    let mut loaded = Ranges::new();
    loaded.extend([(0, value.0), (value.1, file.len() as u64)]);
    match tiff_structure(&file, &loaded) {
        Structure::Need(r) => assert!(r.overlaps(value.0, value.1), "the walk asks for the value: {:?}", r.spans()),
        other => panic!("without the value: {other:?}"),
    }
}

/// A chain of directories longer than the reader's cap: the reader keeps the first 1024, and the walk, which cannot know which
/// directories the reader read past its cap, refuses (it is the whole file).
#[test]
fn a_chain_past_the_readers_directory_cap_is_refused() {
    let chain = |n: u64| {
        let mut t = Tiff::new(false, false);
        let mut next = 0;
        let mut first = 0;
        // written backwards so each directory knows its next
        for i in (0..n).rev() {
            let w = t.write_ifd(&[E::long(t::IMAGE_WIDTH, &[i as u32])], next);
            next = w.at;
            first = w.at;
        }
        t.set_first(first);
        t.out
    };
    let cap = lcc_tiff::DEFAULT_MAX_IFDS as u64;
    let at = chain(cap);
    assert_eq!(lcc_tiff::Tiff::parse(&at).expect("reads").ifds.len() as u64, cap);
    assert!(matches!(tiff_structure(&at, &all_loaded(&at)), Structure::Loaded(_)));
    let over = chain(cap + 1);
    assert_eq!(lcc_tiff::Tiff::parse(&over).expect("reads").ifds.len() as u64, cap, "the reader stops at its cap");
    assert!(matches!(tiff_structure(&over, &all_loaded(&over)), Structure::Refused(_)));
}

// ---- Ready means what the whole file gives: real DNGs, every coding, with the observers a consumer runs -------------------

use lcc_raw::{
    BlackLevel, Cfa, ColorData, DngCompression, DngPreview, DngWriteOptions, Mat3, OpcodeLists, Orientation, RawData, RawFormat, RawImage, Rect,
};

/// A deterministic stream of 12-bit samples that does not compress (so the coded strips and tiles stay over the planner's
/// threshold whatever the coding).
fn noise(seed: u64) -> impl FnMut() -> u16 {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    move || {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        (x.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 52) as u16 & 0x0fff
    }
}

fn noisy_mosaic(w: usize, h: usize, seed: u64) -> RawImage {
    let mut n = noise(seed);
    let data: Vec<u16> = (0..w * h).map(|_| 64 + n() % 3900).collect();
    RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Some(Cfa::bayer("RGGB").expect("a pattern")),
        bits: 12,
        black: BlackLevel::uniform(64.0),
        white: vec![4095.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(2, 2, w - 4, h - 4),
        orientation: Orientation::Rotate90,
        color: ColorData {
            illuminant: [21, 0],
            color_matrix: [Some(Mat3([[0.7, -0.1, -0.05], [-0.4, 1.2, 0.2], [-0.1, 0.2, 0.6]])), None],
            as_shot_neutral: Some([0.5, 1.0, 0.7]),
            ..Default::default()
        },
        wb_multipliers: None,
        linearized: false,
        opcodes: OpcodeLists::default(),
        metadata: lcc_meta::Metadata {
            make: Some("Test".into()),
            model: Some("Noise Cam".into()),
            iso: Some(400),
            exposure_time: Some(1.0 / 250.0),
            f_number: Some(2.8),
            focal_length: Some(35.0),
            lens_model: Some("A lens whose name is long enough to be kept out of line".into()),
            ..Default::default()
        },
        lens_metadata: Default::default(),
        pixel_aspect: 1.0,
    }
}

fn jpeg(w: u32, h: u32) -> Vec<u8> {
    use lcc_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 29 % 241) as u8).collect();
    encode_jpeg(&EncodeImage::new(w, h, 3, Samples::U8(&rgb)), 90, ChromaSubsampling::S420, &EncodeMeta::default()).expect("a JPEG")
}

/// When the plan says Ready, a consumer of the buffer sees what a consumer of the whole file sees, with the skipped bytes
/// zero and again 0xFF: the header probe, the metadata an import reads, the embedded previews at several sizes with their
/// colour space, and the sensor window. For every way a DNG's strips are coded, in both byte orders, with an Exif directory
/// and a preview sub-image: and the plan is Ready, with sample bytes held back, so the test is not vacuous.
#[test]
fn a_ready_plan_of_a_dng_is_what_the_whole_file_gives() {
    let codings: [(&str, DngCompression); 4] = [
        ("uncompressed", DngCompression::Uncompressed),
        ("lossless JPEG tiles", DngCompression::Lj92 { tile: 256 }),
        ("deflate tiles", DngCompression::Deflate { tile: 128, half: false }),
        ("lossy JPEG tiles", DngCompression::LossyJpeg { tile: 128, quality: 95, long_edge: None }),
    ];
    for (name, compression) in codings {
        for order in [lcc_tiff::ByteOrder::Little, lcc_tiff::ByteOrder::Big] {
            for with_preview in [false, true] {
                let raw = noisy_mosaic(640, 480, 7);
                let preview = with_preview.then(|| DngPreview { jpeg: jpeg(96, 64), color_space: Some(lcc_raw::PreviewColorSpace::AdobeRgb) });
                let opts = DngWriteOptions { compression, order, exif: true, preview, ..Default::default() };
                let file = lcc_raw::write_dng(&raw, &opts).expect("a DNG");
                let what = format!("{name}, {order:?}, preview {with_preview}");
                let whole = observe(&file);
                assert_eq!(whole.format, Some(RawFormat::Dng), "{what}");
                assert!(whole.info.starts_with("Ok("), "{what}: the whole file's probe fails: {}", whole.info);
                assert_eq!(whole.preview.is_some(), with_preview, "{what}: the preview is what the file was given (the premise)");
                for (plan_name, plan_fn) in [("header", run as fn(&[u8], u64, u8) -> Run), ("preview", run_preview as fn(&[u8], u64, u8) -> Run)] {
                    for fill in [0u8, 0xFF] {
                        let r = plan_fn(&file, 64 * KIB, fill);
                        assert_eq!(r.plan, HeaderPlan::Ready, "{what}, {plan_name} plan, fill {fill:#x}");
                        assert!(r.loaded.total() < file.len() as u64, "{what}, {plan_name} plan: nothing is held back (the premise)");
                        assert_eq!(observe(&r.buf), whole, "{what}, {plan_name} plan, fill {fill:#x}: the buffer differs from the file");
                    }
                }
            }
        }
    }
}

/// A one-image TIFF of `make` (no DNG version) whose image is photometric `photometric` and coded `compression`.
fn tiff_of_make(make: &str, photometric: u16, compression: u16) -> Vec<u8> {
    let mut t = Tiff::new(false, false);
    t.append(&[0x3C; 64]);
    let mut entries = dng_ifd_entries(false, photometric, &[(8, 64)]);
    entries.retain(|e| e.tag != t::DNG_VERSION && e.tag != t::COMPRESSION);
    entries.push(E::short(t::COMPRESSION, &[compression]));
    entries.push(E::ascii(t::MAKE, make));
    entries.sort_by_key(|e| e.tag);
    let w = t.write_ifd(&entries, 0);
    t.set_first(w.at);
    t.out
}

/// One table says which formats' header probes read samples, and every site of the plan asks it: the formats that do
/// (NEF, ORF, PEF) are planned whole, an ORF before anything of it is loaded but its first bytes; a compressed Samsung strip
/// is planned whole for a header plan and not for a preview, which decodes none; a TIFF raw no reader here decodes is not
/// planned as if it were one; and a DNG is planned in part.
#[test]
fn the_formats_whose_header_probe_reads_samples_are_planned_whole() {
    // an ORF: the plan knows from the magic, with only the first 16 bytes in hand
    let mut orf = tiff_of_make("OLYMPUS", CFA, 1);
    orf[2..4].copy_from_slice(b"RO");
    assert_eq!(lcc_raw::probe(&orf), Some(RawFormat::Orf), "the premise");
    assert!(lcc_tiff::Tiff::parse(&orf).is_ok(), "and the reader reads it");
    let mut head = Ranges::new();
    head.insert(0, 16);
    assert!(matches!(lcc_raw::sparse::header_plan(&orf, &head), HeaderPlan::Whole(_)), "an ORF is planned whole at once");
    assert!(matches!(lcc_raw::sparse::preview_plan(&orf, &head), HeaderPlan::Whole(_)), "and for a preview");

    let plan_of = |file: &[u8]| (run(file, file.len() as u64, 0).plan, run_preview(file, file.len() as u64, 0).plan);
    let whole = |p: &HeaderPlan| matches!(p, HeaderPlan::Whole(_));
    // formats by their Make and a CFA image
    for (make, format) in [("NIKON CORPORATION", RawFormat::Nrw), ("PENTAX", RawFormat::Pef)] {
        let file = tiff_of_make(make, CFA, 1);
        assert_eq!(lcc_raw::probe(&file), Some(format), "the premise: {make} reads as {format:?}");
        let (header, preview) = plan_of(&file);
        assert!(whole(&header) && whole(&preview), "{make}: {header:?} / {preview:?}");
    }
    // a compressed Samsung strip: its header probe decodes it; a preview plan does not read it
    let srw = tiff_of_make("SAMSUNG", CFA, 32773);
    assert_eq!(lcc_raw::probe(&srw), Some(RawFormat::Srw), "the premise");
    let (header, preview) = plan_of(&srw);
    assert_eq!(header, HeaderPlan::Whole("a compressed SRW header probe decodes its strip"));
    assert_eq!(preview, HeaderPlan::Ready);
    // a raw layout no reader here decodes: not planned as a supported raw
    let other = tiff_of_make("Acme", CFA, 1);
    assert_eq!(lcc_raw::probe(&other), Some(RawFormat::OtherTiff), "the premise");
    assert_eq!(plan_of(&other).0, HeaderPlan::Whole("not a supported raw"));
    // a DNG
    let (dng, _) = tiny_dng_with(false, |_| E::raw(60_000, 99, 1, 0));
    assert_eq!(plan_of(&dng), (HeaderPlan::Ready, HeaderPlan::Ready));
}

/// A TIFF of `make` with a CFA image of the given width, bits and coding whose one strip is `strip` bytes (at 8, after 64
/// bytes of sample data), with a second directory in the chain when `chain` (two directories are what tells a Nikon NEF from
/// a Coolpix NRW).
fn raw_tiff_of(make: &str, width: u32, bits: u16, compression: u16, strip: u64, chain: bool) -> Vec<u8> {
    let mut t = Tiff::new(false, false);
    t.append(&[0x3C; 64]);
    let second = chain.then(|| t.write_ifd(&[E::long(t::IMAGE_WIDTH, &[1])], 0).at);
    let mut entries = dng_ifd_entries(false, CFA, &[(8, strip)]);
    entries.retain(|e| !matches!(e.tag, t::DNG_VERSION | t::IMAGE_WIDTH | t::COMPRESSION | t::BITS_PER_SAMPLE));
    entries.push(E::long(t::IMAGE_WIDTH, &[width]));
    entries.push(E::short(t::COMPRESSION, &[compression]));
    entries.push(E::short(t::BITS_PER_SAMPLE, &[bits]));
    entries.push(E::ascii(t::MAKE, make));
    entries.sort_by_key(|e| e.tag);
    let w = t.write_ifd(&entries, second.unwrap_or(0));
    t.set_first(w.at);
    t.out
}

/// Every format whose header probe reads sample data (`header_probe_of`'s `Samples` rows: NEF, NRW, ORF, PEF, Epson ERF and
/// Mamiya MEF) is planned whole, for a header plan and for a preview plan, from a file of its own shape: a row dropped from
/// the table would plan a file of that format in part and hand its header probe zeros where it reads samples. (The table is a
/// `match` over every `RawFormat` variant with no wildcard arm, so a format added to the enum does not compile until it is
/// given a row; this test is what holds each existing row to the planner's behaviour.)
#[test]
fn every_format_whose_header_probe_reads_samples_is_planned_whole() {
    let mut orf = tiff_of_make("OLYMPUS", CFA, 1);
    orf[2..4].copy_from_slice(b"RO");
    let files: Vec<(RawFormat, Vec<u8>)> = vec![
        // a Nikon whose file has a second directory is a NEF, one with a single directory an NRW
        (RawFormat::Nef, raw_tiff_of("NIKON CORPORATION", 1, 16, 1, 64, true)),
        (RawFormat::Nrw, raw_tiff_of("NIKON CORPORATION", 1, 16, 1, 64, false)),
        (RawFormat::Orf, orf),
        (RawFormat::Pef, raw_tiff_of("PENTAX", 1, 16, 1, 64, false)),
        // Epson: 12 bits, coding 32769, a strip of 16-byte blocks of ten samples (a width that is a multiple of 10)
        (RawFormat::Erf, raw_tiff_of("EPSON", 10, 12, 32769, 16, false)),
        // Mamiya: 12 bits, uncompressed, 1.5 bytes a pixel (an even width)
        (RawFormat::Mef, raw_tiff_of("Mamiya", 2, 12, 1, 3, false)),
    ];
    for (format, file) in &files {
        assert_eq!(lcc_raw::probe(file), Some(*format), "the premise: this file is a {format:?}");
        assert!(lcc_tiff::Tiff::parse(file).is_ok(), "{format:?}: the premise: the reader reads it");
        for (what, r) in [("header", run(file, file.len() as u64, 0)), ("preview", run_preview(file, file.len() as u64, 0))] {
            assert_eq!(r.plan, HeaderPlan::Whole("its header probe reads samples"), "{format:?}, {what} plan");
        }
        // and the plan of a fully loaded buffer says so at once, with no round of loading
        let mut head = Ranges::new();
        head.insert(0, file.len() as u64);
        assert_eq!(lcc_raw::sparse::header_plan(file, &head), HeaderPlan::Whole("its header probe reads samples"), "{format:?}");
    }
    // the formats planned in part are not in that list: a DNG and a Sony ARW
    let (dng, _) = tiny_dng_with(false, |_| E::raw(60_000, 99, 1, 0));
    assert_eq!(run(&dng, dng.len() as u64, 0).plan, HeaderPlan::Ready);
    let arw = raw_tiff_of("SONY", 1, 16, 1, 64, false);
    assert_eq!(lcc_raw::probe(&arw), Some(RawFormat::Arw), "the premise");
    assert_eq!(run(&arw, arw.len() as u64, 0).plan, HeaderPlan::Ready);
}

// ---- a preview that is the raw image's own strip: a lossy DNG's DCT picture, one tile over the threshold -----------------

/// The single chunk of the first image coded `compression` in `file`: its `(offset, end)`.
fn single_chunk_of(file: &[u8], compression: u16) -> Option<(u64, u64)> {
    let tiff = lcc_tiff::Tiff::parse(file).ok()?;
    tiff.all_ifds().into_iter().filter(|i| i.u16(t::COMPRESSION) == Some(compression)).find_map(|i| {
        let c = i.image().ok()?.single_chunk(file.len() as u64)?;
        Some((c.offset, c.offset + c.len))
    })
}

/// A DNG of 640 x 480 noise with its picture in one tile (the tile size is the format's largest) of the given coding, and a
/// small JPEG preview sub-image beside it.
fn one_tile_dng(compression: DngCompression) -> Vec<u8> {
    let preview = Some(DngPreview { jpeg: jpeg(96, 64), color_space: None });
    let opts = DngWriteOptions { compression, exif: true, preview, ..Default::default() };
    lcc_raw::write_dng(&noisy_mosaic(640, 480, 11), &opts).expect("a DNG")
}

/// A lossy DNG's picture is a DCT JPEG in an image of LinearRaw photometry, and `embedded_preview` takes any single JPEG
/// chunk of the file as a candidate, so when that picture is one tile over the planner's threshold it is a preview the whole
/// file shows (here the largest, and what a request over the small preview's size gets) and a hole in the plan: Ready over
/// its first 64 KiB and zeros used to hand the preview consumer a truncated JPEG with a zero tail. The preview plan now
/// reads every JPEG a preview may be taken from; a lossless-JPEG image (not a displayable picture) is still held back.
#[test]
fn a_preview_plan_reads_a_lossy_dngs_picture_when_it_is_one_chunk() {
    let file = one_tile_dng(DngCompression::LossyJpeg { tile: 2048, quality: 95, long_edge: None });
    let (start, end) = single_chunk_of(&file, 34892).expect("the premise: the picture is one chunk");
    assert!(end - start >= BULK, "the premise: the picture's JPEG is {} bytes", end - start);
    let whole = observe(&file);
    assert!(whole.preview.is_some_and(|(len, _)| len as u64 >= BULK - 1), "the premise: the whole file's preview is that picture");
    let full = lcc_raw::embedded_preview(&file).expect("a preview");
    assert_eq!(
        lcc_raw::embedded_preview_covering(&file, 100_000).as_deref(),
        Some(full.as_slice()),
        "the premise: a request over the small preview's size gets it too"
    );
    for fill in [0u8, 0xFF] {
        let r = run_preview(&file, 64 * KIB, fill);
        assert_eq!(r.plan, HeaderPlan::Ready, "fill {fill:#x}");
        assert!(r.loaded.contains(start, end), "fill {fill:#x}: the picture's JPEG is loaded whole");
        assert_eq!(
            lcc_raw::embedded_preview(&r.buf).as_deref(),
            Some(full.as_slice()),
            "fill {fill:#x}: the preview is the whole file's, byte for byte"
        );
        for edge in [1u32, 512, 1500, 100_000] {
            assert_eq!(
                lcc_raw::embedded_preview_covering(&r.buf, edge),
                lcc_raw::embedded_preview_covering(&file, edge),
                "fill {fill:#x}, edge {edge}: the JPEG a request of that size gets"
            );
        }
        assert_eq!(observe(&r.buf), whole, "fill {fill:#x}");
    }
    // a header plan reads no preview: the same picture is held back
    let header = run(&file, 64 * KIB, 0);
    assert_eq!(header.plan, HeaderPlan::Ready);
    assert!(
        !header.loaded.contains(start, end) && header.loaded.total() < file.len() as u64 - (BULK - HEAD_AT_LEAST),
        "a header plan holds the picture back"
    );
}

/// A lossless-JPEG image (the raw's own coding) in one tile over the threshold is a candidate too, but not a displayable one,
/// so a preview plan still holds it back: the fix does not read every single-chunk raw whole.
#[test]
fn a_preview_plan_still_holds_back_a_lossless_raw_in_one_chunk() {
    let file = one_tile_dng(DngCompression::Lj92 { tile: 2048 });
    let (start, end) = single_chunk_of(&file, 7).expect("the premise: the raw is one chunk");
    assert!(end - start >= BULK, "the premise: {} bytes", end - start);
    let whole = observe(&file);
    let r = run_preview(&file, 64 * KIB, 0);
    assert_eq!(r.plan, HeaderPlan::Ready);
    assert!(!r.loaded.contains(start, end) && r.loaded.contains(start, start + HEAD_AT_LEAST), "the raw is held back past its head");
    assert_eq!(observe(&r.buf), whole);
}

/// A candidate JPEG that starts like one but whose frame header is past the kept head (two 64 KiB application segments before
/// it) cannot be judged from what the plan keeps: the plan is the whole file, not a Ready over a head that says nothing.
#[test]
fn a_preview_jpeg_whose_frame_header_is_past_the_kept_head_is_planned_whole() {
    let real = jpeg(64, 48);
    let mut strip = vec![0xFF, 0xD8];
    for _ in 0..2 {
        strip.extend_from_slice(&[0xFF, 0xE2, 0xFF, 0xFF]);
        strip.extend(vec![0u8; 0xFFFF - 2]);
    }
    strip.extend_from_slice(&real[2..]);
    // the file's own picture says nothing past the JPEG, which ends at its EOI
    strip.resize(300 * 1024, 0);
    let mut t = Tiff::new(false, false);
    let mut entries = dng_ifd_entries(false, LINEAR_RAW, &[(DATA_AT, strip.len() as u64)]);
    entries.retain(|e| e.tag != t::COMPRESSION);
    entries.push(E::short(t::COMPRESSION, &[34892]));
    entries.sort_by_key(|e| e.tag);
    t.write_ifd(&entries, 0);
    t.zero_to(DATA_AT);
    let mut file = std::mem::take(&mut t.out);
    file.extend_from_slice(&strip);
    assert!(lcc_raw::embedded_preview(&file).is_some(), "the premise: the whole file shows this JPEG as its preview");
    let r = run_preview(&file, 64 * KIB, 0);
    assert_eq!(r.plan, HeaderPlan::Whole("a preview JPEG whose frame header is not in its kept head"));
}

/// A JPEG that a `JPEGInterchangeFormat` pointer names inside the raw image's strip (past the head the plan keeps) is read
/// whole for a preview, and the rest of the strip is still held back: the plan cannot look at a JPEG whose first bytes it
/// is not loading, so it loads it.
#[test]
fn a_preview_the_interchange_tags_name_inside_a_raw_strip_is_read_whole() {
    let real = jpeg(64, 48);
    let strip_len = 600 * KIB;
    let jpeg_at = DATA_AT + 200 * KIB;
    let mut t = Tiff::new(false, false);
    let mut entries = dng_ifd_entries(false, CFA, &[(DATA_AT, strip_len)]);
    entries.push(E::long(t::JPEG_INTERCHANGE_FORMAT, &[jpeg_at as u32]));
    entries.push(E::long(t::JPEG_INTERCHANGE_FORMAT_LENGTH, &[real.len() as u32]));
    entries.sort_by_key(|e| e.tag);
    t.write_ifd(&entries, 0);
    t.zero_to(DATA_AT);
    let mut file = std::mem::take(&mut t.out);
    file.resize((DATA_AT + strip_len) as usize, 0x3C);
    file[jpeg_at as usize..jpeg_at as usize + real.len()].copy_from_slice(&real);
    let whole = observe(&file);
    assert!(whole.preview.is_some(), "the premise: the whole file shows that JPEG");
    let r = run_preview(&file, 64 * KIB, 0);
    assert_eq!(r.plan, HeaderPlan::Ready);
    assert!(r.loaded.contains(jpeg_at, jpeg_at + real.len() as u64), "the JPEG is loaded");
    assert!(
        !r.loaded.overlaps(DATA_AT + 2 * HEAD_AT_LEAST, jpeg_at) && !r.loaded.overlaps(jpeg_at + real.len() as u64, DATA_AT + strip_len),
        "and the rest of the strip is not"
    );
    assert_eq!(observe(&r.buf), whole);
}

// ---- every byte range a preview may be taken from is read whole, whichever the source ------------------------------------

/// The bytes of a raw image's one strip (so over the threshold: held back past its first 64 KiB) that a preview source's
/// JPEG is stored inside, as a camera that keeps its picture in its raw strip, or a crafted file, would.
const SOURCE_STRIP: u64 = 600 * KIB;
/// Where a source's picture lies inside that strip: past the 64 KiB head the plan keeps.
const SOURCE_AT: u64 = DATA_AT + 200 * KIB;

/// One kind of preview source (what `lcc_raw::embedded_preview` may take a picture from), as a file whose picture lies inside
/// its raw image's strip: the file, the picture's bytes, and where they are.
struct SourceFile {
    name: &'static str,
    file: Vec<u8>,
    payload: Vec<u8>,
    /// Where the picture starts.
    at: u64,
}

/// A JPEG XL file as far as `embedded_preview` looks at one: the codestream signature and bytes after it.
fn jxl_stub() -> Vec<u8> {
    let mut v = vec![0xff, 0x0a];
    v.extend((0..3000u32).map(|i| (i % 251) as u8));
    v
}

/// A Nikon (version 3) maker note whose directory points at a PreviewIFD holding a `JPEGInterchangeFormat` pair: every offset
/// in it is relative to the note's TIFF header, 10 bytes in. 66 bytes.
fn nikon_note(rel: u32, len: u32) -> Vec<u8> {
    let le32 = |v: u32| v.to_le_bytes().to_vec();
    let entry = |tag: u16, v: u32| [tag.to_le_bytes().to_vec(), 4u16.to_le_bytes().to_vec(), le32(1), le32(v)].concat();
    [
        b"Nikon\0\x02\x10\0\0".to_vec(),
        b"II*\0".to_vec(),
        le32(8),
        1u16.to_le_bytes().to_vec(),
        entry(0x0011, 26),
        le32(0),
        2u16.to_le_bytes().to_vec(),
        entry(t::JPEG_INTERCHANGE_FORMAT, rel),
        entry(t::JPEG_INTERCHANGE_FORMAT_LENGTH, len),
        le32(0),
    ]
    .concat()
}

/// An Olympus maker note (new style) whose directory points at a CameraSettings directory with the preview's start (relative
/// to the note's start) and length. 60 bytes.
fn olympus_note(rel: u32, len: u32) -> Vec<u8> {
    let le32 = |v: u32| v.to_le_bytes().to_vec();
    let entry = |tag: u16, v: u32| [tag.to_le_bytes().to_vec(), 4u16.to_le_bytes().to_vec(), le32(1), le32(v)].concat();
    [
        b"OLYMPUS\0II\x03\0".to_vec(),
        1u16.to_le_bytes().to_vec(),
        entry(0x2020, 30),
        le32(0),
        2u16.to_le_bytes().to_vec(),
        entry(0x0101, rel),
        entry(0x0102, len),
        le32(0),
    ]
    .concat()
}

/// A plain maker note (a bare directory, absolute offsets) holding a `JPEGInterchangeFormat` pair. 30 bytes.
fn plain_note(at: u32, len: u32) -> Vec<u8> {
    let le32 = |v: u32| v.to_le_bytes().to_vec();
    let entry = |tag: u16, v: u32| [tag.to_le_bytes().to_vec(), 4u16.to_le_bytes().to_vec(), le32(1), le32(v)].concat();
    [2u16.to_le_bytes().to_vec(), entry(t::JPEG_INTERCHANGE_FORMAT, at), entry(t::JPEG_INTERCHANGE_FORMAT_LENGTH, len), le32(0)].concat()
}

/// A file of every source `embedded_preview` reads: a DNG-shaped TIFF whose one CFA strip is 600 KiB, with the source's
/// picture inside the strip and the one tag, child directory or maker note that points at it.
fn source_files() -> Vec<SourceFile> {
    const UNDEFINED: u16 = 7;
    let picture = jpeg(160, 120);
    assert!(picture.len() > 1024, "the premise: a picture of {} bytes is an undefined-type value worth looking at", picture.len());
    let len = picture.len() as u32;
    let mut out = Vec::new();
    let mut add = |name: &'static str, payload: Vec<u8>, build: &dyn Fn(&mut Tiff, &mut Vec<E>)| {
        let mut t = Tiff::new(false, false);
        let mut ifd0 = dng_ifd_entries(false, CFA, &[(DATA_AT, SOURCE_STRIP)]);
        build(&mut t, &mut ifd0);
        ifd0.sort_by_key(|e| e.tag);
        let w = t.write_ifd(&ifd0, 0);
        t.set_first(w.at);
        assert!(t.len() <= DATA_AT, "{name}: the directories fit before the sample data");
        t.zero_to(DATA_AT);
        let mut file = std::mem::take(&mut t.out);
        file.resize((DATA_AT + SOURCE_STRIP) as usize, 0x3C);
        file[SOURCE_AT as usize..SOURCE_AT as usize + payload.len()].copy_from_slice(&payload);
        out.push(SourceFile { name, file, payload, at: SOURCE_AT });
    };
    // a child image of another coding whose one chunk is the picture
    let child = |t: &mut Tiff, compression: u16, payload_len: u64| {
        let mut e = dng_ifd_entries(false, RGB, &[(SOURCE_AT, payload_len)]);
        e.retain(|e| !matches!(e.tag, t::DNG_VERSION | t::COMPRESSION));
        e.push(E::short(t::COMPRESSION, &[compression]));
        e.sort_by_key(|e| e.tag);
        t.write_ifd(&e, 0).at
    };
    add("an undefined-type tag value", picture.clone(), &|_, ifd0| ifd0.push(E::raw(0xc000, UNDEFINED, u64::from(len), SOURCE_AT)));
    add("JPEGInterchangeFormat", picture.clone(), &|_, ifd0| {
        ifd0.push(E::long(t::JPEG_INTERCHANGE_FORMAT, &[SOURCE_AT as u32]));
        ifd0.push(E::long(t::JPEG_INTERCHANGE_FORMAT_LENGTH, &[len]));
    });
    add("the one chunk of a JPEG-coded image", picture.clone(), &|t, ifd0| {
        let at = child(t, 7, u64::from(len));
        ifd0.push(E::pointer(false, t::SUB_IFDS, &[at]));
    });
    let jxl = jxl_stub();
    let jxl_len = jxl.len() as u64;
    add("the one chunk of a JPEG XL image", jxl, &|t, ifd0| {
        let at = child(t, t::compression::JPEG_XL, jxl_len);
        ifd0.push(E::pointer(false, t::SUB_IFDS, &[at]));
    });
    add("a plain maker note's JPEGInterchangeFormat", picture.clone(), &|t, ifd0| {
        let exif = t.write_ifd(&[E::bytes(t::MAKER_NOTE, UNDEFINED, plain_note(SOURCE_AT as u32, len))], 0).at;
        ifd0.push(E::pointer(false, t::EXIF_IFD, &[exif]));
    });
    add("Nikon's PreviewIFD, relative to the maker note", picture.clone(), &|t, ifd0| {
        let w = t.write_ifd(&[E::bytes(t::MAKER_NOTE, UNDEFINED, nikon_note(0, len))], 0);
        let note_at = w.value_at(t::MAKER_NOTE);
        let rel = SOURCE_AT - (note_at + 10);
        t.patch(note_at, &nikon_note(rel as u32, len));
        ifd0.push(E::pointer(false, t::EXIF_IFD, &[w.at]));
    });
    add("Olympus's CameraSettings preview", picture, &|t, ifd0| {
        let w = t.write_ifd(&[E::bytes(t::MAKER_NOTE, UNDEFINED, olympus_note(0, len))], 0);
        let note_at = w.value_at(t::MAKER_NOTE);
        t.patch(note_at, &olympus_note((SOURCE_AT - note_at) as u32, len));
        ifd0.push(E::pointer(false, t::EXIF_IFD, &[w.at]));
    });
    out
}

/// A Fujifilm RAF whose header names its embedded JPEG (offset at 84, length at 88) inside the raw image's strip.
fn raf_with_the_jpeg_in_its_strip() -> SourceFile {
    let (mut file, strip_at) = raf_with_strip(SOURCE_STRIP);
    let payload = jpeg(160, 120);
    let at = strip_at + 200 * KIB;
    file[at as usize..at as usize + payload.len()].copy_from_slice(&payload);
    file[84..88].copy_from_slice(&(at as u32).to_be_bytes());
    file[88..92].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    SourceFile { name: "a RAF's header JPEG", file, payload, at }
}

/// Every kind of source a preview may be taken from, stored inside a raw image's strip (a range the plan holds back) is read
/// whole by a preview plan and the preview is the whole file's: the planner and `embedded_preview` take their ranges from one
/// function, so a source the reader reads cannot be one the plan forgets (a lossy DNG's chunk was the first, the ones in a maker
/// note were not covered, Nikon's relative to the note's base, a RAF's JPEG was not asked for at all). The strip past the picture
/// is still held back, so the plan is not just reading the file whole. Removing any source from `find_sources` fails here:
/// the reader loses its preview, or the plan hands it a truncated one.
#[test]
fn every_source_of_a_preview_inside_a_raw_strip_is_read_whole() {
    let mut files = source_files();
    files.push(raf_with_the_jpeg_in_its_strip());
    for f in files {
        let (at, end) = (f.at, f.at + f.payload.len() as u64);
        let whole = observe(&f.file);
        assert_eq!(
            lcc_raw::embedded_preview(&f.file).as_deref(),
            Some(f.payload.as_slice()),
            "{}: the premise: the whole file's preview is the picture",
            f.name
        );
        // (a RAF's JPEG is read by a header plan as well, for its metadata; the other sources by a preview plan)
        let mut plans: Vec<(&str, fn(&[u8], u64, u8) -> Run)> = vec![("preview", run_preview)];
        if f.name.starts_with("a RAF") {
            plans.push(("header", run));
        }
        for (plan_name, plan_fn) in plans {
            for fill in [0u8, 0xFF] {
                let r = plan_fn(&f.file, 64 * KIB, fill);
                let what = format!("{}, {plan_name} plan, fill {fill:#x}", f.name);
                assert_eq!(r.plan, HeaderPlan::Ready, "{what}");
                assert!(r.loaded.contains(at, end), "{what}: the picture is loaded whole");
                assert!(!r.loaded.overlaps(end + 8 * KIB, f.file.len() as u64), "{what}: the strip past the picture is held back");
                assert_eq!(lcc_raw::embedded_preview(&r.buf).as_deref(), Some(f.payload.as_slice()), "{what}: the preview");
                assert_eq!(observe(&r.buf), whole, "{what}");
            }
        }
    }
}

/// A Hasselblad-style plain CFA TIFF (3FR / FFF): its only preview is an uncompressed RGB image in IFD0, bigger than the
/// planner's bulk threshold. The header plan reads it whole, as `embedded_preview` does, so a file read in part shows the
/// same preview as the whole file (the nightly's coverage-1639.fff read zeros there).
#[test]
fn a_plain_cfa_tiffs_rgb_preview_is_read_by_the_header_plan() {
    use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags as t};
    let (pw, ph) = (320u32, 300u32);
    let rgb: Vec<u8> = (0..pw * ph * 3).map(|i| (i % 251) as u8 ^ 0x5c).collect();
    let (rw, rh) = (512u32, 400u32);
    let raw_samples: Vec<u8> = (0..rw * rh).flat_map(|i| (((i * 37) % 4000) as u16 + 300).to_le_bytes()).collect();
    let mut raw = IfdBuilder::new();
    raw.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
    raw.set(t::IMAGE_WIDTH, Value::Long(vec![rw]));
    raw.set(t::IMAGE_LENGTH, Value::Long(vec![rh]));
    raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
    raw.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![1]));
    raw.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::CFA]));
    raw.set(t::COMPRESSION, Value::Short(vec![t::compression::NONE]));
    raw.set_image(ImageData::Strips { rows_per_strip: rh, strips: vec![raw_samples] });
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![1]));
    ifd0.set(t::IMAGE_WIDTH, Value::Long(vec![pw]));
    ifd0.set(t::IMAGE_LENGTH, Value::Long(vec![ph]));
    ifd0.set(t::BITS_PER_SAMPLE, Value::Short(vec![8, 8, 8]));
    ifd0.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]));
    ifd0.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::RGB]));
    ifd0.set(t::COMPRESSION, Value::Short(vec![t::compression::NONE]));
    ifd0.set(t::MAKE, Value::Ascii("Hasselblad".into()));
    ifd0.set(t::COLOR_MATRIX_1, Value::SRational(vec![(5, 10), (-1, 10), (0, 10), (-5, 10), (12, 10), (3, 10), (-1, 10), (2, 10), (6, 10)]));
    ifd0.set(t::AS_SHOT_NEUTRAL, Value::Rational(vec![(2, 5), (1, 1), (3, 5)]));
    ifd0.set_image(ImageData::Strips { rows_per_strip: ph, strips: vec![rgb] });
    ifd0.add_sub_ifd(raw);
    let file = TiffWriter::default().write(&[ifd0]).expect("a TIFF");
    assert_eq!(lcc_raw::probe(&file), Some(lcc_raw::RawFormat::CfaTiff));
    let whole = lcc_raw::embedded_preview(&file);
    assert!(whole.is_some(), "the RGB image is the file's preview");
    for fill in [0u8, 0xff] {
        let r = run(&file, 64 * 1024, fill);
        assert_eq!(r.plan, HeaderPlan::Ready, "fill {fill:#x}");
        assert!(r.loaded.total() < file.len() as u64, "the raw samples are not read");
        assert!(lcc_raw::embedded_preview(&r.buf) == whole, "fill {fill:#x}: the preview read in part differs from the whole file's");
    }
}

/// A DNG whose preview JPEG is over the planner's bulk threshold (a Hasselblad L1D-20c's is 0.7 MB): the header plan reads it
/// whole, as `embedded_preview` takes it, so a file read in part shows the whole file's preview (the nightly's
/// coverage-3009.dng read zeros past the JPEG's first 64 KiB); the raw image is still held back.
#[test]
fn a_dngs_preview_over_the_threshold_is_read_by_the_header_plan() {
    use lcc_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let (w, h) = (960u32, 640u32);
    let mut n = noise(11);
    let rgb: Vec<u8> = (0..w * h * 3).map(|_| (n() >> 4) as u8).collect();
    let big = encode_jpeg(&EncodeImage::new(w, h, 3, Samples::U8(&rgb)), 95, ChromaSubsampling::S444, &EncodeMeta::default()).expect("a JPEG");
    assert!(big.len() as u64 > BULK, "the premise: the preview is over the threshold ({} bytes)", big.len());
    let raw = noisy_mosaic(1536, 1024, 5);
    let opts = DngWriteOptions {
        compression: DngCompression::Uncompressed,
        preview: Some(DngPreview { jpeg: big, color_space: None }),
        ..Default::default()
    };
    let file = lcc_raw::write_dng(&raw, &opts).expect("a DNG");
    let whole = observe(&file);
    assert!(whole.preview.is_some_and(|(len, _)| len as u64 > BULK), "the premise: the big JPEG is the file's preview");
    for fill in [0u8, 0xFF] {
        let r = run(&file, 64 * KIB, fill);
        assert_eq!(r.plan, HeaderPlan::Ready, "fill {fill:#x}");
        assert!(r.loaded.total() < file.len() as u64, "fill {fill:#x}: the raw samples are held back");
        assert_eq!(observe(&r.buf), whole, "fill {fill:#x}: the buffer differs from the file");
    }
}
