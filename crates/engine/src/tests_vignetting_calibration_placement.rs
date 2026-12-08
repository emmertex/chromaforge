//! The flat-field panel's placement reads: the header only, never the whole raw, and in the app off the UI thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lcc_catalog::PhotoId;
use lcc_color::Mat3;
use lcc_geom::Orientation;
use lcc_meta::Metadata;
use lcc_raw::{BlackLevel, Cfa, ColorData, DngWriteOptions, OpcodeLists, RawData, RawFormat, RawImage, Rect};

use super::{Lookup, Placements, read};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lcc-ffplace-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A Bayer DNG of `w` × `h` 16-bit samples (about `2·w·h` bytes), with a default crop inside its active area.
fn dng(w: usize, h: usize) -> Vec<u8> {
    let data = (0..w * h).map(|i| (1000 + (i * 7919) % 2000) as u16).collect();
    let raw = RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Some(Cfa::bayer("RGGB").unwrap()),
        bits: 14,
        black: BlackLevel::uniform(64.0),
        white: vec![16383.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(8, 6, w - 16, h - 12),
        orientation: Orientation::Rotate90,
        color: ColorData {
            illuminant: [21, 0],
            color_matrix: [Some(Mat3::IDENTITY), None],
            as_shot_neutral: Some([1.0, 1.0, 1.0]),
            ..Default::default()
        },
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata: Metadata { make: Some("Test".into()), model: Some("Flat Cam".into()), ..Default::default() },
        lens_metadata: Default::default(),
    };
    lcc_raw::write_dng(&raw, &DngWriteOptions::default()).unwrap()
}

/// The Optics panel used to read the whole raw (tens of MB from a slow drive) on the UI thread for every photo it
/// showed. Now only the header is read, and it places the picture exactly as the whole file does.
#[test]
fn the_placement_comes_from_the_header_alone() {
    let d = temp_dir("header");
    let bytes = dng(3000, 2000);
    let path = d.join("big.dng");
    std::fs::write(&path, &bytes).unwrap();
    let whole = crate::files::placement_of(&bytes);
    assert!(whole.is_some(), "the fixture places");
    let r = read(path.to_str().unwrap()).unwrap();
    assert_eq!(r.placed, whole, "the header gives what the whole file gives");
    assert_eq!(r.total, bytes.len() as u64);
    assert!(r.read * 20 < r.total, "read {} of {} bytes: more than the header", r.read, r.total);
    // not a raw, and no file: unplaced, nothing read beyond the start
    let text = d.join("notes.dng");
    std::fs::write(&text, vec![b'x'; 3 << 20]).unwrap();
    let r = read(text.to_str().unwrap()).unwrap();
    assert_eq!(r.placed, None);
    assert!(r.read <= super::PREFIXES[1], "{}", r.read);
    assert!(read(d.join("gone.dng").to_str().unwrap()).is_none());
    let _ = std::fs::remove_dir_all(&d);
}

/// In the app the caller never waits for the file: the first ask is pending, the worker reads the header, wakes the
/// UI and moves the generation on, and the answer is then known (without reading again).
#[test]
fn the_app_reads_placements_in_the_background() {
    let d = temp_dir("background");
    let bytes = dng(1200, 800);
    let path = d.join("a.dng");
    std::fs::write(&path, &bytes).unwrap();
    let path = path.to_str().unwrap().to_string();
    let woken = Arc::new(AtomicUsize::new(0));
    let mut p = Placements::default();
    let w = woken.clone();
    p.run_in_background(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }));
    let id = PhotoId(7);
    assert_eq!(p.get(id, &path), Lookup::Pending);
    let g0 = p.generation();
    let start = Instant::now();
    while woken.load(Ordering::SeqCst) == 0 {
        assert!(start.elapsed() < Duration::from_secs(20), "the worker never answered");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(p.generation() > g0);
    assert_eq!(p.get(id, &path), Lookup::Known(crate::files::placement_of(&bytes)));
    // the same photo now at another path (another library): asked again, not taken from the old file
    let other = d.join("b.dng");
    std::fs::write(&other, b"not a raw").unwrap();
    assert_eq!(p.get(id, other.to_str().unwrap()), Lookup::Pending);
    let _ = std::fs::remove_dir_all(&d);
}

/// Everywhere else (CLI, MCP, tests) the answer is read at once, as before.
#[test]
fn without_a_worker_the_answer_is_read_at_once() {
    let d = temp_dir("sync");
    let bytes = dng(1200, 800);
    let path = d.join("a.dng");
    std::fs::write(&path, &bytes).unwrap();
    let p = Placements::default();
    assert_eq!(p.get(PhotoId(1), path.to_str().unwrap()), Lookup::Known(crate::files::placement_of(&bytes)));
    assert_eq!(p.get(PhotoId(2), d.join("gone.dng").to_str().unwrap()), Lookup::Known(None));
    let _ = std::fs::remove_dir_all(&d);
}

/// A NEF-like TIFF (Nikon make, a CFA raw sub-image of 8 x 4 samples, an Exif directory with a maker note that states a
/// sensor window of the frame's size on a 100 x 80 sensor), its directories at the start of the file and the maker note's
/// bytes moved to offset `note_at` (the Exif entry's pointer is pointed there; `None`: left where the writer put it), and
/// `tail` bytes of zeros after everything (sample data).
fn nef_with_window(note_at: Option<usize>, tail: usize) -> Vec<u8> {
    use lcc_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value, tags as t};
    let mut raw = IfdBuilder::new();
    raw.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
    raw.set(t::IMAGE_WIDTH, Value::Long(vec![8]));
    raw.set(t::IMAGE_LENGTH, Value::Long(vec![4]));
    raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
    raw.set(t::COMPRESSION, Value::Short(vec![t::compression::NONE]));
    raw.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::CFA]));
    raw.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
    raw.set(t::CFA_PATTERN_EP, Value::Byte(vec![2, 1, 1, 0]));
    raw.set_image(ImageData::Strips { rows_per_strip: 4, strips: vec![vec![0u8; 8 * 4 * 2]] });
    // the maker note's sensor window (`CropHiSpeed`, 0x001b): the 8 x 4 frame at (36, 0) of a 100 x 80 sensor
    let mut note = IfdBuilder::new();
    note.set(0x001b, Value::Short(vec![3, 100, 80, 8, 4, 36, 0]));
    let mut maker_note = b"Nikon\0\x02\x10\0\0".to_vec();
    maker_note.extend(TiffWriter::new(ByteOrder::Big, false).write(&[note]).expect("the note writes"));
    let mut exif = IfdBuilder::new();
    exif.set(t::MAKER_NOTE, Value::Undefined(maker_note));
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(t::MAKE, Value::Ascii("NIKON CORPORATION".into()));
    ifd0.set(t::MODEL, Value::Ascii("NIKON TEST".into()));
    ifd0.set_child(t::EXIF_IFD, exif);
    ifd0.add_sub_ifd(raw);
    let mut bytes = TiffWriter::new(ByteOrder::Big, false).write(&[ifd0]).expect("the file writes");
    if let Some(at) = note_at {
        let tiff = lcc_tiff::Tiff::parse(&bytes).expect("a TIFF");
        let exif = tiff.exif().expect("an Exif directory");
        let note = exif.get(t::MAKER_NOTE).expect("a maker note");
        let (from, len) = (note.offset as usize, note.count());
        let copy = bytes[from..from + len].to_vec();
        // the entry of the maker note in the Exif directory: its value pointer is the 4 bytes at +8
        let table = exif.offset as usize + 2;
        let entry = (0..exif.entries.len())
            .map(|i| table + 12 * i)
            .find(|&p| u16::from_be_bytes([bytes[p], bytes[p + 1]]) == t::MAKER_NOTE)
            .expect("the entry");
        bytes[entry + 8..entry + 12].copy_from_slice(&(at as u32).to_be_bytes());
        bytes.resize(at, 0);
        bytes.extend_from_slice(&copy);
    }
    bytes.resize(bytes.len() + tail, 0);
    bytes
}

/// What a header reader sees of a file's first `prefix` bytes in a buffer of its length (the rest zeros).
fn placed_from_prefix(bytes: &[u8], prefix: usize) -> Option<lcc_raw::gaintable::SourcePlacement> {
    let mut buf = vec![0u8; bytes.len()];
    let n = prefix.min(bytes.len());
    buf[..n].copy_from_slice(&bytes[..n]);
    crate::files::placement_of(&buf)
}

/// A NEF's header probe reads samples, so the planner hands it back whole and `read` tries zero-padded prefixes. A prefix
/// answer used to be taken whenever it placed the photo at all: a maker note past the prefix reads as absent, the sensor
/// window with it, and the placement without a window is a plausible one that is not the file's. A prefix answers now only
/// when it holds the file's whole TIFF structure: the maker note at 1.5 MiB (past the first prefix, inside the second) and
/// at 9 MiB (past both: the whole file is read) both place the photo as the whole file does, window included.
#[test]
fn a_prefix_answers_only_when_it_holds_the_whole_header() {
    let d = temp_dir("nef-window");
    for (what, at) in [("a maker note past the first prefix", 3 << 19), ("a maker note past both prefixes", 9 << 20)] {
        let bytes = nef_with_window(Some(at), 0);
        let note_at = {
            let tiff = lcc_tiff::Tiff::parse(&bytes).expect("a TIFF");
            tiff.exif().and_then(|e| e.get(lcc_tiff::tags::MAKER_NOTE)).map(|e| e.offset).expect("a maker note")
        };
        assert!(note_at >= super::PREFIXES[0], "{what}: the premise: the note is at {note_at}");
        let whole = crate::files::placement_of(&bytes).expect("the whole file places");
        assert!(whole.window.is_some(), "{what}: the premise: the file states a window");
        let first = placed_from_prefix(&bytes, super::PREFIXES[0] as usize);
        assert!(
            first.is_some() && first != Some(whole),
            "{what}: the premise: a zero-padded first prefix still places it, without the window: {first:?}"
        );
        let path = d.join("window.nef");
        std::fs::write(&path, &bytes).unwrap();
        let r = read(path.to_str().unwrap()).expect("the file reads");
        assert_eq!(r.placed, Some(whole), "{what}: the placement is the whole file's");
        assert_eq!(r.total, bytes.len() as u64);
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The other side: a NEF whose whole structure is inside the first prefix is placed from it, without reading the sample data
/// that follows (the file is 3 MiB; the answer is what the whole file gives).
#[test]
fn a_prefix_that_holds_the_whole_header_is_taken_without_reading_further() {
    let d = temp_dir("nef-window-near");
    let bytes = nef_with_window(None, 3 << 20);
    let whole = crate::files::placement_of(&bytes).expect("the whole file places");
    assert!(whole.window.is_some(), "the premise: the file states a window");
    let path = d.join("near.nef");
    std::fs::write(&path, &bytes).unwrap();
    let r = read(path.to_str().unwrap()).expect("the file reads");
    assert_eq!(r.placed, Some(whole));
    assert!(r.read <= super::PREFIXES[0] && r.read * 2 < r.total, "read {} of {} bytes: the first prefix was enough", r.read, r.total);
    let _ = std::fs::remove_dir_all(&d);
}

/// A monochrome 16-bit FITS image of `w` x `h` samples: a raw this build places (its header probe says the size) whose layout
/// is not a TIFF, so the planner hands it back whole and `header_is_loaded` has no directories to check.
fn fits(w: usize, h: usize) -> Vec<u8> {
    let card = |text: String| format!("{text:<80}");
    let kw = |name: &str, value: usize| card(format!("{name:<8}= {value:>20}"));
    let cards =
        [card("SIMPLE  =                    T".to_string()), kw("BITPIX", 16), kw("NAXIS", 2), kw("NAXIS1", w), kw("NAXIS2", h), card("END".into())];
    let mut out: Vec<u8> = cards.concat().into_bytes();
    out.resize(out.len().div_ceil(2880) * 2880, b' ');
    out.resize(out.len() + w * h * 2, 0);
    out.resize(out.len().div_ceil(2880) * 2880, 0);
    out
}

/// A raw that is not TIFF-structured has no directories whose tags a prefix could cut off, so the first prefix answers for it as
/// it did before the structure check (T05: without the arm that accepts it the check fails for it, and the file is read whole).
#[test]
fn a_raw_that_is_not_a_tiff_is_placed_from_the_first_prefix() {
    let d = temp_dir("fits");
    let bytes = fits(800, 800);
    assert!(bytes.len() as u64 > super::PREFIXES[0], "the premise: the file is {} bytes, over the first prefix", bytes.len());
    assert_eq!(lcc_raw::probe(&bytes), Some(RawFormat::Fits), "the premise: a raw that is not a TIFF");
    let whole = crate::files::placement_of(&bytes).expect("the whole file places");
    let path = d.join("image.fits");
    std::fs::write(&path, &bytes).unwrap();
    let r = read(path.to_str().unwrap()).expect("the file reads");
    assert_eq!(r.placed, Some(whole), "the placement is the whole file's");
    assert!(r.read <= super::PREFIXES[0], "read {} of {} bytes: the first prefix was enough", r.read, r.total);
    let _ = std::fs::remove_dir_all(&d);
}

/// [`nef_with_window`]'s file with its maker note rewritten to state the same window through an entry whose values lie 1.5 MiB
/// into the file, outside the note's own bytes, and `tail` bytes of zeros after them.
fn nef_with_distant_window(tail: usize) -> Vec<u8> {
    let mut bytes = nef_with_window(None, 0);
    let note = {
        let tiff = lcc_tiff::Tiff::parse(&bytes).expect("a TIFF");
        let e = tiff.exif().and_then(|e| e.get(lcc_tiff::tags::MAKER_NOTE)).expect("a maker note");
        (e.offset as usize, e.count())
    };
    let value_at = 3usize << 19;
    // the note's TIFF header is 10 bytes in: `Nikon\0`, a version, then `II*\0`, the directory's offset (8), one entry
    let mut blob = b"Nikon\0\x02\x10\0\0II*\0".to_vec();
    blob.extend(8u32.to_le_bytes());
    blob.extend(1u16.to_le_bytes());
    for field in [
        0x001bu16.to_le_bytes().to_vec(),
        3u16.to_le_bytes().to_vec(),
        7u32.to_le_bytes().to_vec(),
        ((value_at - (note.0 + 10)) as u32).to_le_bytes().to_vec(),
    ] {
        blob.extend(field);
    }
    blob.extend(0u32.to_le_bytes());
    assert!(blob.len() <= note.1, "the premise: the new note fits the old one's bytes");
    blob.resize(note.1, 0);
    bytes[note.0..note.0 + note.1].copy_from_slice(&blob);
    bytes.resize(value_at, 0);
    bytes.extend([3u16, 100, 80, 8, 4, 36, 0].iter().flat_map(|v| v.to_le_bytes()));
    bytes.resize(bytes.len() + tail, 0);
    bytes
}

/// A maker note whose directory points at values past the note's own bytes (and past the first prefix) is not whole in that
/// prefix: its sensor window would read as absent from the zeros, and the placement without it is a plausible one (F15: the
/// walk covered the note as one value, not what its parse reads). The second prefix holds the value and answers with the window.
#[test]
fn a_note_whose_values_lie_past_the_first_prefix_is_placed_from_the_second() {
    let d = temp_dir("nef-distant");
    let bytes = nef_with_distant_window(8 << 20);
    let whole = crate::files::placement_of(&bytes).expect("the whole file places");
    assert!(whole.window.is_some(), "the premise: the file states a window");
    let first = placed_from_prefix(&bytes, super::PREFIXES[0] as usize);
    assert!(first.is_some() && first != Some(whole), "the premise: the first prefix places it, without the window: {first:?}");
    let path = d.join("distant.nef");
    std::fs::write(&path, &bytes).unwrap();
    let r = read(path.to_str().unwrap()).expect("the file reads");
    assert_eq!(r.placed, Some(whole), "the placement is the whole file's, window included");
    assert_eq!(r.read, super::PREFIXES[1], "the second prefix answered: read {} of {} bytes", r.read, r.total);
    let _ = std::fs::remove_dir_all(&d);
}

/// A NEF over 8 MiB whose maker note is at 2 MiB (past the first prefix, inside the second) is placed from the second prefix, its
/// window included, without reading the 7 MiB of sample data after it (T05).
#[test]
fn a_nef_with_its_note_inside_the_second_prefix_is_not_read_whole() {
    let d = temp_dir("nef-second");
    let bytes = nef_with_window(Some(2 << 20), 7 << 20);
    let note_at = {
        let tiff = lcc_tiff::Tiff::parse(&bytes).expect("a TIFF");
        tiff.exif().and_then(|e| e.get(lcc_tiff::tags::MAKER_NOTE)).map(|e| e.offset).expect("a maker note")
    };
    assert!(note_at >= super::PREFIXES[0] && note_at + 4096 < super::PREFIXES[1], "the premise: the note is at {note_at}");
    assert!(bytes.len() as u64 > super::PREFIXES[1], "the premise: the file is {} bytes, over the second prefix", bytes.len());
    let whole = crate::files::placement_of(&bytes).expect("the whole file places");
    assert!(whole.window.is_some(), "the premise: the file states a window");
    let path = d.join("second.nef");
    std::fs::write(&path, &bytes).unwrap();
    let r = read(path.to_str().unwrap()).expect("the file reads");
    assert_eq!(r.placed, Some(whole), "the placement is the whole file's, window included");
    assert_eq!(r.read, super::PREFIXES[1], "the second prefix answered: read {} of {} bytes", r.read, r.total);
    let _ = std::fs::remove_dir_all(&d);
}

/// A read that fails (the file can't be opened for the moment) is not the file's answer: it is not kept for the file's size and
/// modification time, so the next ask reads it again instead of holding "not a raw" until the file changes.
#[cfg(unix)]
#[test]
fn a_failed_read_is_not_kept_until_the_file_changes() {
    use std::os::unix::fs::PermissionsExt;
    let d = temp_dir("transient");
    let path = d.join("flaky.dng");
    std::fs::write(&path, dng(64, 48)).unwrap();
    let whole = crate::files::placement_of(&std::fs::read(&path).unwrap()).expect("the file places");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&path).is_ok() {
        lcc_testkit::skip!(System, "this user reads files whatever their permissions");
        let _ = std::fs::remove_dir_all(&d);
        return;
    }
    let p = Placements::default();
    let id = PhotoId(7);
    assert_eq!(p.get(id, path.to_str().unwrap()), Lookup::Known(None), "unreadable: no placement");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(p.get(id, path.to_str().unwrap()), Lookup::Known(Some(whole)), "readable again, the same size and time: read again");
    // and an answer that was read is kept: the file is not opened again (it is made unreadable, and the answer stays)
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(p.get(id, path.to_str().unwrap()), Lookup::Known(Some(whole)), "a read answer is kept for the file's stamp");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A measurement over real raws (not in CI): `LCC_PLACEMENT_DIRS="dir;dir" cargo test -p lcc-engine --lib
/// placement_of_real_raws -- --ignored --nocapture`. Every raw the whole file places must be placed the same from
/// its header, and the bytes read are printed.
#[test]
#[ignore]
fn placement_of_real_raws() {
    let dirs = std::env::var("LCC_PLACEMENT_DIRS").unwrap_or_default();
    let (mut files, mut same, mut read_total, mut size_total) = (0, 0, 0u64, 0u64);
    for dir in dirs.split(';').filter(|d| !d.is_empty()) {
        let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
        entries.sort();
        for p in entries {
            let Ok(bytes) = std::fs::read(&p) else { continue };
            let Some(whole) = crate::files::placement_of(&bytes) else { continue };
            files += 1;
            let start = Instant::now();
            let r = read(p.to_str().unwrap()).unwrap();
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            let ok = r.placed == Some(whole);
            same += usize::from(ok);
            read_total += r.read;
            size_total += r.total;
            println!(
                "{} {:<44} read {:>9} of {:>10} bytes ({:.2} %) in {ms:.1} ms",
                if ok { "same" } else { "DIFFERS" },
                p.file_name().unwrap().to_string_lossy(),
                r.read,
                r.total,
                r.read as f64 * 100.0 / r.total as f64
            );
            if !ok {
                println!("    whole {whole:?}\n    header {:?}", r.placed);
            }
        }
    }
    println!("{same} of {files} placed the same; read {read_total} of {size_total} bytes");
    assert_eq!(same, files);
}
