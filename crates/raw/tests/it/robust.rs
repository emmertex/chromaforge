//! Malformed-input robustness: decoding random or corrupted files must never panic.

use lcc_raw::gaintable::GainTableMap;
use lcc_raw::opcodes::{Area, Opcode, WR2_LEN};
use lcc_raw::{
    BlackLevel, Cfa, ColorData, DngCompression, DngWriteOptions, Method, OpcodeHeader, OpcodeLists, Orientation, RawData, RawFormat, RawImage, Rect,
};
use proptest::prelude::*;

/// The area of the 24 x 16 seed picture (one plane).
const SEED_AREA: Area = Area { top: 0, left: 0, bottom: 16, right: 24, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 };

/// The opcodes of the seed DNG, one list each, with every kind a list reads (all well formed, so the seed's own decode applies
/// them and a byte flip in their blobs reaches the parsers and the appliers): `OpcodeList1` the stored-sample fixes,
/// `OpcodeList2` the gain map and the per-column and per-row passes, `OpcodeList3` the lens warps and the vignette fix.
fn seed_opcodes() -> OpcodeLists {
    let mut wr2 = [0.0; WR2_LEN];
    wr2[..3].copy_from_slice(&[1.0, 0.02, -0.01]);
    (wr2[17], wr2[18]) = (0.0, 1.0);
    OpcodeLists {
        list1: vec![
            Opcode::FixBadPixelsConstant { constant: 0, bayer_phase: 0, header: Default::default() },
            Opcode::FixBadPixelsList { bayer_phase: 0, points: vec![(3, 4)], rects: vec![[1, 1, 3, 3]], header: Default::default() },
            Opcode::MapTable { area: SEED_AREA, table: (0..4096u16).map(|i| i.saturating_mul(16)).collect(), header: Default::default() },
        ],
        list2: vec![
            Opcode::GainMap {
                area: SEED_AREA,
                points_v: 2,
                points_h: 2,
                spacing: [1.0, 1.0],
                origin: [0.0, 0.0],
                map_planes: 1,
                gains: vec![1.0, 1.1, 0.9, 1.0],
                header: Default::default(),
            },
            Opcode::ScalePerColumn { area: SEED_AREA, scales: vec![1.0; 24], header: Default::default() },
            Opcode::DeltaPerRow { area: SEED_AREA, deltas: vec![0.0; 16], header: Default::default() },
        ],
        list3: vec![
            Opcode::WarpRectilinear2 { planes: vec![wr2; 3], center: [0.5, 0.5], reciprocal: false, header: Default::default() },
            Opcode::FixVignetteRadial { k: [0.1, 0.0, 0.0, 0.0, 0.0], center: [0.5, 0.5], header: Default::default() },
            Opcode::WarpRectilinear { planes: vec![[1.0, 0.01, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() },
        ],
        ..Default::default()
    }
}

/// The seed DNG's `ProfileGainTableMap`: a 2 x 2 grid of two-point tables (a version 1 tag).
fn seed_gain_map() -> GainTableMap {
    GainTableMap {
        points_v: 2,
        points_h: 2,
        points_n: 2,
        spacing_v: 1.0,
        spacing_h: 1.0,
        origin_v: 0.0,
        origin_h: 0.0,
        weights: [0.0, 1.0, 0.0, 0.0, 0.0],
        gamma: 1.0,
        gains: vec![1.0, 1.5, 1.0, 2.0, 1.0, 2.5, 1.0, 3.0],
    }
}

fn sample(comp: DngCompression) -> Vec<u8> {
    let (w, h) = (24usize, 16usize);
    let data: Vec<u16> = (0..w * h).map(|i| (i * 97 % 4000) as u16).collect();
    let raw = RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Some(Cfa::bayer("RGGB").unwrap()),
        bits: 12,
        black: BlackLevel::uniform(64.0),
        white: vec![4095.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: Orientation::Normal,
        // (a mosaic with the opcode lists and the gain table map a real phone or camera DNG carries: the byte flips of
        // `mutated_dngs_never_panic` land in them, and the opcode and gain table parsers and appliers run on what comes out)
        color: ColorData {
            profile: lcc_raw::profile::ProfileLook { gain_table_map: Some(seed_gain_map()), ..Default::default() },
            ..ColorData::default()
        },
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: seed_opcodes(),
        metadata: Default::default(),
        lens_metadata: Default::default(),
    };
    lcc_raw::write_dng(&raw, &DngWriteOptions { compression: comp, ..Default::default() }).unwrap()
}

/// Where the seed's opcode lists and its gain table map sit in `data` (the byte ranges the file stores them at): the
/// bytes [`lcc_raw::opcodes::write_list`] and [`GainTableMap::to_bytes`] make, found in the file. A seed that does not hold
/// them (a writer that dropped one) fails here instead of leaving the tests below to flip bytes in nothing.
fn seed_blob_ranges(data: &[u8]) -> Vec<std::ops::Range<usize>> {
    let o = seed_opcodes();
    let order = DngWriteOptions::default().order;
    let blobs = [
        lcc_raw::opcodes::write_list(&o.list1),
        lcc_raw::opcodes::write_list(&o.list2),
        lcc_raw::opcodes::write_list(&o.list3),
        seed_gain_map().to_bytes(order).1,
    ];
    blobs
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let at = data.windows(b.len()).position(|w| w == &b[..]).unwrap_or_else(|| panic!("blob {i} is not in the seed file"));
            at..at + b.len()
        })
        .collect()
}

fn exercise(bytes: &[u8]) {
    let _ = lcc_raw::probe(bytes);
    let _ = lcc_raw::embedded_preview(bytes);
    if let Ok(img) = lcc_raw::decode(bytes)
        && img.width * img.height <= 1 << 16
    {
        let _ = img.opcodes.summary();
        let _ = img.normalized();
        let _ = img.develop(Method::Ahd);
        let _ = img.develop_binned(2, 1.0);
        let xy = lcc_raw::color::as_shot_white_xy(&img);
        let _ = lcc_raw::color::camera_transform(&img, xy);
        // a gain table map a flipped byte left readable evaluates to a number (1.0 where it cannot be evaluated)
        if let Some(map) = &img.color.profile.gain_table_map {
            for (x, y) in [(0.0, 0.0), (0.5, 0.5), (1.0, 1.0), (-3.0, 7.0)] {
                assert!(map.gain([0.2, 0.5, 0.9], x, y).is_finite(), "{map:?}");
            }
        }
    }
    let _ = lcc_raw::probe_info(bytes);
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 400, .. ProptestConfig::default() })]

    #[test]
    fn mutated_dngs_never_panic(flips in proptest::collection::vec((any::<usize>(), any::<u8>()), 1..24), cut in any::<usize>(), lj in any::<bool>()) {
        let mut data = sample(if lj { DngCompression::Lj92 { tile: 16 } } else { DngCompression::Uncompressed });
        for (i, v) in flips {
            let n = data.len();
            data[i % n] = v;
        }
        let keep = if cut % 3 == 0 { cut % data.len() } else { data.len() };
        exercise(&data[..keep]);
    }

    /// Flips inside the opcode lists' and the gain table map's own bytes only (a flip anywhere in the file rarely lands in
    /// the few hundred bytes of them): the structure a hostile opcode list has (counts, sizes, plane counts, floats) in
    /// every combination a few random bytes make.
    #[test]
    fn mutated_opcode_and_gain_table_blobs_never_panic(
        flips in proptest::collection::vec((any::<usize>(), any::<usize>(), any::<u8>()), 1..16),
        lj in any::<bool>(),
    ) {
        let mut data = sample(if lj { DngCompression::Lj92 { tile: 16 } } else { DngCompression::Uncompressed });
        let ranges = seed_blob_ranges(&data);
        for (which, i, v) in flips {
            let r = &ranges[which % ranges.len()];
            data[r.start + i % r.len()] = v;
        }
        exercise(&data);
    }

    #[test]
    fn random_tiff_like_bytes_never_panic(mut data in proptest::collection::vec(any::<u8>(), 8..700), kind in 0usize..4) {
        let heads: [&[u8]; 4] = [b"II*\0\x08\0\0\0", b"MM\0*\0\0\0\x08", b"II*\0\x10\0\0\0CR\x02\0", b"II+\0\x08\0\0\0"];
        let h = heads[kind];
        let n = h.len().min(data.len());
        data[..n].copy_from_slice(&h[..n]);
        exercise(&data);
    }

    #[test]
    fn random_lj92_never_panics(data in proptest::collection::vec(any::<u8>(), 0..400)) {
        let mut s = vec![0xff, 0xd8, 0xff, 0xc3, 0, 11, 12, 0, 8, 0, 8, 1, 1, 0x11, 0];
        s.extend_from_slice(&data);
        let _ = lcc_raw::ljpeg::decode(&s, 1 << 20);
    }
}

#[test]
fn truncation_at_every_length() {
    for comp in
        [DngCompression::Uncompressed, DngCompression::Lj92 { tile: 16 }, DngCompression::LossyJpeg { tile: 16, quality: 80, long_edge: None }]
    {
        let d = sample(comp);
        for n in (0..d.len()).step_by(7) {
            exercise(&d[..n]);
        }
    }
}

#[test]
fn hostile_dimensions_are_rejected_quickly() {
    // a DNG claiming a 60000 × 60000 16-bit image with 10 bytes of data
    use lcc_tiff::tags as t;
    use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value};
    let mut ifd = IfdBuilder::new();
    ifd.set(t::DNG_VERSION, Value::Byte(vec![1, 4, 0, 0]));
    ifd.set(t::IMAGE_WIDTH, Value::Long(vec![60000]));
    ifd.set(t::IMAGE_LENGTH, Value::Long(vec![60000]));
    ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
    ifd.set(t::PHOTOMETRIC, Value::Short(vec![32803]));
    ifd.set(t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2]));
    ifd.set(t::COMPRESSION, Value::Short(vec![7]));
    ifd.set_image(ImageData::Tiles { tile_width: 60000, tile_height: 60000, tiles: vec![vec![0xff, 0xd8, 0xff, 0xd9]] });
    let bytes = TiffWriter::default().write(&[ifd]).unwrap();
    // rejected, not decoded: a decode that tried to allocate the claimed image would hang or die,
    // so completion within a generous deadline (not a stopwatch) is the proof
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(lcc_raw::decode(&bytes).is_err());
    });
    assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(120)), Ok(true), "hostile dimensions are rejected without hanging");
}

/// A Bayer DNG whose `BlackLevel` is a FLOAT holding NaN (or infinity), and a float CFA DNG with
/// NaN samples: every normalised sample came out NaN, and AHD's green estimate clamped between two
/// NaN neighbours, which panics (the 1:1 view and every export of such a file). Non-finite levels
/// read as 0 and non-finite samples as black: the photo develops to finite numbers.
#[test]
fn non_finite_black_levels_and_samples_develop() {
    use lcc_tiff::tags as t;
    use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value};
    let (w, h) = (32u32, 16u32);
    for black in [Value::Float(vec![f32::NAN]), Value::Double(vec![f64::INFINITY]), Value::Float(vec![64.0, f32::NAN, 64.0, 64.0])] {
        let mut ifd = IfdBuilder::new();
        ifd.set(t::DNG_VERSION, Value::Byte(vec![1, 4, 0, 0]));
        ifd.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
        ifd.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
        ifd.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
        ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
        ifd.set(t::COMPRESSION, Value::Short(vec![1]));
        ifd.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::CFA]));
        ifd.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
        ifd.set(t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2]));
        ifd.set(t::BLACK_LEVEL_REPEAT_DIM, Value::Short(vec![2, 2]));
        ifd.set(t::BLACK_LEVEL, black.clone());
        ifd.set(t::WHITE_LEVEL, Value::Long(vec![4095]));
        let strip: Vec<u8> = (0..w * h).flat_map(|i| (100 + (i * 37 % 3000) as u16).to_le_bytes()).collect();
        ifd.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![strip] });
        let bytes = TiffWriter::default().write(&[ifd]).unwrap();
        let img = lcc_raw::decode(&bytes).unwrap_or_else(|e| panic!("{black:?}: {e}"));
        let rgb = img.develop(Method::Ahd).unwrap();
        assert!(rgb.data.iter().flatten().all(|v| v.is_finite()), "{black:?}: finite output");
        let _ = img.develop(Method::Ppg);
    }
    // float samples: a block of NaN and infinities in the middle of the mosaic
    let (w, h) = (24usize, 16usize);
    let data: Vec<f32> = (0..w * h)
        .map(|i| match (i % w, i / w) {
            (8..=13, 5..=10) => f32::NAN,
            (2, _) => f32::INFINITY,
            _ => (i * 97 % 1000) as f32 / 1000.0,
        })
        .collect();
    let raw = RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::F32(data),
        cfa: Some(Cfa::bayer("RGGB").unwrap()),
        bits: 32,
        black: BlackLevel::uniform(0.0),
        white: vec![1.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: Orientation::Normal,
        color: ColorData::default(),
        wb_multipliers: None,
        linearized: false,
        opcodes: OpcodeLists::default(),
        metadata: Default::default(),
        lens_metadata: Default::default(),
        pixel_aspect: 1.0,
    };
    for img in [raw.clone(), lcc_raw::decode(&lcc_raw::write_dng(&raw, &DngWriteOptions::default()).unwrap()).unwrap()] {
        let rgb = img.develop(Method::Ahd).unwrap();
        assert!(rgb.data.iter().flatten().all(|v| v.is_finite()), "float NaN samples: finite output");
    }
}

// CR3, ARW6, VC-5, RAF and NEF HE containers: the per-container table in `src/vendor/container_robust.rs`
// (it builds its seeds from the crate's own test encoders).

/// The seed carries what the tests above flip bytes in: all of its opcodes read back and applied, no declared opcode
/// missing, its gain table map read, and each blob where `seed_blob_ranges` finds it (for both codings).
#[test]
fn the_seed_dng_carries_every_opcode_and_the_gain_table_map() {
    for comp in [DngCompression::Uncompressed, DngCompression::Lj92 { tile: 16 }] {
        let bytes = sample(comp);
        let ranges = seed_blob_ranges(&bytes);
        assert_eq!(ranges.len(), 4);
        let img = lcc_raw::decode(&bytes).unwrap();
        let s = img.opcodes.summary();
        assert_eq!((s.applied, s.unread, s.left_out(), s.skipped_by_rule), (9, 0, 0, 0), "{comp:?}: {s:?}");
        assert_eq!(img.opcodes.list3, seed_opcodes().list3);
        assert_eq!(img.color.profile.gain_table_map, Some(seed_gain_map()));
    }
}

// ---- hostile opcode lists through the DNG reader ----

fn u(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_be_bytes()).collect()
}

fn d(v: &[f64]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_be_bytes()).collect()
}

fn f(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_be_bytes()).collect()
}

fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.iter().flat_map(|p| p.iter().copied()).collect()
}

/// The 32 x 16 picture of the hostile-list DNGs, as an opcode area (one plane).
const FULL: [u32; 8] = [0, 0, 16, 32, 0, 1, 1, 1];

/// One opcode as a list stores it: id, version, flags, size, parameters.
fn frame(id: u32, flags: u32, params: &[u8]) -> Vec<u8> {
    frame_versioned(id, 0x0103_0000, flags, params)
}

/// [`frame`] with the version word given.
fn frame_versioned(id: u32, version: u32, flags: u32, params: &[u8]) -> Vec<u8> {
    cat(&[&u(&[id, version, flags, params.len() as u32]), params])
}

/// A list: the count it declares, then the frames.
fn list(declared: u32, frames: &[&[u8]]) -> Vec<u8> {
    cat(&[&u(&[declared]), &frames.concat()])
}

/// The two opcodes of the real writer a hostile one is put between: they must read back as they were written.
fn good_a() -> Opcode {
    Opcode::FixBadPixelsConstant { constant: 7, bayer_phase: 0, header: Default::default() }
}

fn good_b() -> Opcode {
    Opcode::DeltaPerRow {
        area: Area { top: 0, left: 0, bottom: 16, right: 32, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 },
        deltas: vec![0.0; 16],
        header: Default::default(),
    }
}

/// The frames (no count) the real writer makes of one opcode.
fn written(op: &Opcode) -> Vec<u8> {
    lcc_raw::opcodes::write_list(std::slice::from_ref(op))[4..].to_vec()
}

/// A 32 x 16 CFA DNG (16-bit, uncompressed) with `tags` (the opcode lists) set to the given bytes in the raw directory.
fn dng_with_blobs(tags: &[(u16, Vec<u8>)]) -> Vec<u8> {
    use lcc_tiff::tags as t;
    use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value};
    let (w, h) = (32u32, 16u32);
    let mut ifd = IfdBuilder::new();
    ifd.set(t::DNG_VERSION, Value::Byte(vec![1, 6, 0, 0]));
    ifd.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
    ifd.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
    ifd.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
    ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
    ifd.set(t::COMPRESSION, Value::Short(vec![1]));
    ifd.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::CFA]));
    ifd.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
    ifd.set(t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2]));
    ifd.set(t::BLACK_LEVEL, Value::Long(vec![64]));
    ifd.set(t::WHITE_LEVEL, Value::Long(vec![4095]));
    for (tag, blob) in tags {
        ifd.set(*tag, Value::Undefined(blob.clone()));
    }
    let strip: Vec<u8> = (0..w * h).flat_map(|i| (100 + (i * 37 % 3000) as u16).to_le_bytes()).collect();
    ifd.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![strip] });
    TiffWriter::default().write(&[ifd]).unwrap()
}

/// The three opcode-list tags of a DNG, with the list a case is about in each: `OpcodeList1` (applied while the file is
/// read, to the stored samples), 2 (in `normalized`) and 3 (in `develop`).
const LIST_TAGS: [u16; 3] = [lcc_tiff::tags::OPCODE_LIST_1, lcc_tiff::tags::OPCODE_LIST_2, lcc_tiff::tags::OPCODE_LIST_3];

/// Decode `bytes`, then run what a reader does with the lists (`normalized`, a full and a binned develop): no panic, and
/// finite samples whatever the list held. Returns the decoded picture for the case's own checks.
fn decode_and_apply(bytes: &[u8], what: &str) -> lcc_raw::RawImage {
    let img = lcc_raw::decode(bytes).unwrap_or_else(|e| panic!("{what}: a hostile opcode list is no reason to refuse the file: {e}"));
    if let Ok(n) = img.normalized() {
        assert!(n.data.iter().all(|v| v.is_finite()), "{what}: normalized samples are finite");
    }
    for rgb in [img.develop(Method::Ahd).ok(), img.develop_binned(2, 1.0).ok().flatten()].into_iter().flatten() {
        assert!(rgb.data.iter().flatten().all(|v| v.is_finite()), "{what}: developed samples are finite");
    }
    assert!(lcc_raw::probe_info(bytes).is_ok(), "{what}: the header-only read takes it too");
    img
}

/// What the file's reader makes of one opcode between two good ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// Read and applied (also when its numbers are extreme or its area odd).
    Applied,
    /// A known opcode whose parameters were refused: read as an unknown opcode and not applied.
    Refused,
    /// A known opcode the reader does not implement (`WarpFisheye`, `TrimBounds`).
    NotImplemented,
    /// An id this reader has no variant for.
    Unrecognised,
}

struct Case {
    what: String,
    id: u32,
    flags: u32,
    params: Vec<u8>,
    verdict: Verdict,
}

fn case(what: &str, id: u32, params: Vec<u8>, verdict: Verdict) -> Case {
    Case { what: what.to_string(), id, flags: 0, params, verdict }
}

/// One `WarpRectilinear2` coefficient set with the valid radii `min..max`.
fn wr2_set(min: f64, max: f64) -> [f64; WR2_LEN] {
    let mut k = [0.0; WR2_LEN];
    k[0] = 1.0;
    k[17] = min;
    k[18] = max;
    k
}

/// `WarpRectilinear2` parameters: the plane count it declares, the sets, the centre, `reciprocalRadial`.
fn wr2_params(declared: u32, sets: &[[f64; WR2_LEN]], centre: [f64; 2], reciprocal: u32) -> Vec<u8> {
    cat(&[&u(&[declared]), &sets.iter().flat_map(|k| d(k)).collect::<Vec<u8>>(), &d(&centre), &u(&[reciprocal])])
}

fn next_up(v: f64) -> f64 {
    f64::from_bits(v.to_bits() + 1)
}

// (a table grouped by opcode, with comments between the groups: pushes read better than one giant `vec![]`)
#[allow(clippy::vec_init_then_push)]
fn hostile_cases() -> Vec<Case> {
    use Verdict::{Applied, NotImplemented, Refused, Unrecognised};
    let one = wr2_set(0.0, 1.0);
    let set_with = |i: usize, v: f64| {
        let mut k = one;
        k[i] = v;
        k
    };
    let area = |a: [u32; 8]| u(&a);
    let mut c = vec![];
    // WarpRectilinear2 (14): the plane count, the exact size, the valid radii (0 <= min < max <= 1: at and just past
    // each end), non-finite and huge numbers, the centre
    c.push(case("WR2: radii 0 and 1, the widest accepted", 14, wr2_params(1, &[one], [0.5, 0.5], 0), Applied));
    c.push(case("WR2: four planes, the most", 14, wr2_params(4, &[one; 4], [0.5, 0.5], 0), Applied));
    c.push(case("WR2: five planes", 14, wr2_params(5, &[one; 5], [0.5, 0.5], 0), Refused));
    c.push(case("WR2: zero planes", 14, wr2_params(0, &[], [0.5, 0.5], 0), Refused));
    c.push(case("WR2: plane count past the data", 14, wr2_params(3, &[one], [0.5, 0.5], 0), Refused));
    c.push(case("WR2: plane count u32::MAX", 14, wr2_params(u32::MAX, &[one], [0.5, 0.5], 0), Refused));
    c.push(case("WR2: a byte too many", 14, cat(&[&wr2_params(1, &[one], [0.5, 0.5], 0), &[0]]), Refused));
    c.push(case("WR2: a byte short", 14, wr2_params(1, &[one], [0.5, 0.5], 0)[..4 + WR2_LEN * 8 + 16 + 3].to_vec(), Refused));
    c.push(case("WR2: max_valid_radius just past 1", 14, wr2_params(1, &[wr2_set(0.0, next_up(1.0))], [0.5, 0.5], 0), Refused));
    c.push(case("WR2: max_valid_radius 1.5", 14, wr2_params(1, &[wr2_set(0.0, 1.5)], [0.5, 0.5], 0), Refused));
    c.push(case("WR2: min_valid_radius equal to max", 14, wr2_params(1, &[wr2_set(0.5, 0.5)], [0.5, 0.5], 0), Refused));
    c.push(case("WR2: min_valid_radius above max", 14, wr2_params(1, &[wr2_set(0.9, 0.2)], [0.5, 0.5], 0), Refused));
    c.push(case("WR2: min_valid_radius below 0", 14, wr2_params(1, &[wr2_set(-1e-9, 1.0)], [0.5, 0.5], 0), Refused));
    c.push(case("WR2: a NaN coefficient", 14, wr2_params(1, &[set_with(3, f64::NAN)], [0.5, 0.5], 0), Refused));
    c.push(case("WR2: an infinite coefficient", 14, wr2_params(1, &[set_with(16, f64::INFINITY)], [0.5, 0.5], 0), Refused));
    c.push(case("WR2: a coefficient of 1e9, the largest accepted", 14, wr2_params(1, &[set_with(1, 1e9)], [0.5, 0.5], 0), Applied));
    c.push(case("WR2: a coefficient just past 1e9", 14, wr2_params(1, &[set_with(1, next_up(1e9))], [0.5, 0.5], 0), Refused));
    c.push(case("WR2: a centre 4 image sizes out, the farthest accepted", 14, wr2_params(1, &[one], [4.0, -4.0], 0), Applied));
    c.push(case("WR2: a centre just past 4", 14, wr2_params(1, &[one], [next_up(4.0), 0.5], 0), Refused));
    c.push(case("WR2: a NaN centre", 14, wr2_params(1, &[one], [f64::NAN, 0.5], 0), Refused));
    c.push(case("WR2: any non-zero reciprocalRadial", 14, wr2_params(1, &[one], [0.5, 0.5], 0xdead_beef), Applied));
    for (what, flags) in [("WR2: flags 3 (the optional bit and one this reader does not keep)", 3), ("WR2: flags 2 (no optional bit)", 2)] {
        c.push(Case { flags, ..case(what, 14, wr2_params(1, &[one], [0.5, 0.5], 0), Applied) });
    }
    c.push(Case { flags: 1, ..case("WR2: optional and malformed", 14, wr2_params(0, &[], [0.5, 0.5], 0), Refused) });
    // WarpRectilinear (1) and WarpFisheye (2)
    let wr = |declared: u32, planes: &[[f64; 6]], centre: [f64; 2]| {
        cat(&[&u(&[declared]), &planes.iter().flat_map(|k| d(k)).collect::<Vec<u8>>(), &d(&centre)])
    };
    c.push(case("WR: one plane", 1, wr(1, &[[1.0, 0.1, 0.0, 0.0, 0.0, 0.0]], [0.5, 0.5]), Applied));
    c.push(case("WR: zero planes", 1, wr(0, &[], [0.5, 0.5]), Refused));
    c.push(case("WR: plane count u32::MAX", 1, wr(u32::MAX, &[[1.0; 6]], [0.5, 0.5]), Refused));
    c.push(case("WR: a plane cut off after five numbers", 1, cat(&[&u(&[1]), &d(&[1.0; 5])]), Refused));
    c.push(case("WR: NaN", 1, wr(1, &[[f64::NAN, 0.0, 0.0, 0.0, 0.0, 0.0]], [0.5, 0.5]), Refused));
    c.push(case("WR: 1.7e308 coefficients", 1, wr(1, &[[1.7e308; 6]], [0.5, 0.5]), Refused));
    c.push(case("Fisheye: one plane", 2, cat(&[&u(&[1]), &d(&[1.0, 0.0, 0.0, 0.0, 0.5, 0.5])]), NotImplemented));
    c.push(case("Fisheye: zero planes", 2, cat(&[&u(&[0]), &d(&[0.5, 0.5])]), Refused));
    // FixVignetteRadial (3)
    c.push(case("vignette: valid", 3, d(&[0.1, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5]), Applied));
    c.push(case("vignette: six numbers of seven", 3, d(&[0.1, 0.0, 0.0, 0.0, 0.0, 0.5]), Refused));
    c.push(case("vignette: NaN", 3, d(&[f64::NAN, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5]), Refused));
    c.push(case("vignette: a centre of 1e300", 3, d(&[0.1, 0.0, 0.0, 0.0, 0.0, 1e300, 0.5]), Refused));
    c.push(case("vignette: coefficients of 1e9 and a centre far out, accepted", 3, d(&[1e9, 1e9, 1e9, 1e9, 1e9, 4.0, -4.0]), Applied));
    // FixBadPixelsConstant (4) and FixBadPixelsList (5)
    c.push(case("bad pixels constant: u32::MAX, u32::MAX", 4, u(&[u32::MAX, u32::MAX]), Applied));
    c.push(case("bad pixels constant: four bytes", 4, u(&[1]), Refused));
    c.push(case("bad pixels constant: no parameters", 4, vec![], Refused));
    c.push(case("bad pixels list: a point and a rect inside the picture", 5, u(&[0, 1, 1, 3, 4, 1, 1, 3, 3]), Applied));
    c.push(case("bad pixels list: points far outside the picture", 5, u(&[0, 1, 0, u32::MAX, u32::MAX]), Applied));
    c.push(case("bad pixels list: a reversed rect", 5, u(&[0, 0, 1, 10, 10, 2, 2]), Applied));
    c.push(case("bad pixels list: a rect over the whole u32 plane", 5, u(&[0, 0, 1, 0, 0, u32::MAX, u32::MAX]), Applied));
    c.push(case("bad pixels list: point count u32::MAX", 5, u(&[0, u32::MAX, 0]), Refused));
    c.push(case("bad pixels list: rect count u32::MAX", 5, u(&[0, 0, u32::MAX]), Refused));
    c.push(case("bad pixels list: half a point", 5, u(&[0, 1, 0, 3]), Refused));
    // TrimBounds (6)
    c.push(case("trim bounds: valid", 6, u(&[1, 1, 10, 10]), NotImplemented));
    c.push(case("trim bounds: three numbers", 6, u(&[1, 1, 10]), Refused));
    // MapTable (7)
    let table = |a: [u32; 8], n: u32, entries: usize| cat(&[&area(a), &u(&[n]), &vec![0x12u8; entries * 2]]);
    c.push(case("map table: one entry", 7, table(FULL, 1, 1), Applied));
    c.push(case("map table: 65536 entries, the most", 7, table(FULL, 65536, 65536), Applied));
    c.push(case("map table: 65537 entries", 7, table(FULL, 65537, 65537), Refused));
    c.push(case("map table: zero entries", 7, table(FULL, 0, 0), Refused));
    c.push(case("map table: u32::MAX entries", 7, table(FULL, u32::MAX, 4), Refused));
    c.push(case("map table: two entries declared, one present", 7, table(FULL, 2, 1), Refused));
    c.push(case("map table: an area of pitch 0 on plane 5 of u32::MAX planes", 7, table([0, 0, 16, 32, 5, u32::MAX, 0, 0], 1, 1), Applied));
    c.push(case("map table: an area whose bottom is above its top", 7, table([10, 10, 2, 2, 0, 1, 1, 1], 1, 1), Applied));
    c.push(case("map table: an area out to u32::MAX", 7, table([0, 0, u32::MAX, u32::MAX, 0, 1, 1, 1], 1, 1), Applied));
    c.push(case("map table: no entries and no count", 7, area(FULL), Refused));
    // MapPolynomial (8): the degree is the coefficient count minus one, 0..=8
    let poly = |degree: u32, coefs: &[f64]| cat(&[&area(FULL), &u(&[degree]), &d(coefs)]);
    c.push(case("polynomial: degree 0", 8, poly(0, &[0.5]), Applied));
    c.push(case("polynomial: degree 8, the highest", 8, poly(8, &[0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]), Applied));
    c.push(case("polynomial: degree 9", 8, poly(9, &[0.0; 10]), Refused));
    c.push(case("polynomial: degree u32::MAX", 8, poly(u32::MAX, &[0.0]), Refused));
    c.push(case("polynomial: degree 1 with one coefficient", 8, poly(1, &[1.0]), Refused));
    c.push(case("polynomial: NaN", 8, poly(1, &[0.0, f64::NAN]), Refused));
    c.push(case("polynomial: a coefficient of 1e9", 8, poly(1, &[0.0, 1e9]), Applied));
    // GainMap (9): points_v, points_h, spacing, origin, map_planes, gains
    let gm = |a: [u32; 8], pv: u32, ph: u32, spacing: [f64; 2], origin: [f64; 2], mp: u32, gains: &[f32]| {
        cat(&[&area(a), &u(&[pv, ph]), &d(&spacing), &d(&origin), &u(&[mp]), &f(gains)])
    };
    let ok = |gains: &[f32]| gm(FULL, 1, 1, [1.0, 1.0], [0.0, 0.0], 1, gains);
    c.push(case("gain map: one point", 9, ok(&[1.2]), Applied));
    c.push(case("gain map: no vertical points", 9, gm(FULL, 0, 2, [1.0, 1.0], [0.0, 0.0], 1, &[]), Refused));
    c.push(case("gain map: no horizontal points", 9, gm(FULL, 2, 0, [1.0, 1.0], [0.0, 0.0], 1, &[]), Refused));
    c.push(case("gain map: no map planes", 9, gm(FULL, 1, 1, [1.0, 1.0], [0.0, 0.0], 0, &[]), Refused));
    c.push(case("gain map: u32::MAX x u32::MAX points", 9, gm(FULL, u32::MAX, u32::MAX, [1.0, 1.0], [0.0, 0.0], 1, &[1.0]), Refused));
    c.push(case("gain map: u32::MAX map planes", 9, gm(FULL, 1, 1, [1.0, 1.0], [0.0, 0.0], u32::MAX, &[1.0]), Refused));
    c.push(case("gain map: a 2 x 2 grid with 3 gains", 9, gm(FULL, 2, 2, [1.0, 1.0], [0.0, 0.0], 1, &[1.0; 3]), Refused));
    c.push(case("gain map: bytes after the gains are ignored", 9, cat(&[&ok(&[1.0]), &[9, 9, 9]]), Applied));
    c.push(case("gain map: NaN spacing", 9, gm(FULL, 1, 1, [f64::NAN, 1.0], [0.0, 0.0], 1, &[1.0]), Refused));
    c.push(case("gain map: spacing 0 reads the first point", 9, gm(FULL, 2, 2, [0.0, 0.0], [0.0, 0.0], 1, &[1.0, 2.0, 3.0, 4.0]), Applied));
    c.push(case("gain map: negative spacing", 9, gm(FULL, 2, 2, [-0.5, -0.5], [0.0, 0.0], 1, &[1.0, 2.0, 3.0, 4.0]), Applied));
    c.push(case("gain map: an origin of 1e300", 9, gm(FULL, 1, 1, [1.0, 1.0], [1e300, 0.0], 1, &[1.0]), Refused));
    c.push(case("gain map: a NaN gain", 9, ok(&[f32::NAN]), Refused));
    c.push(case("gain map: a gain of 1e6, the largest accepted", 9, ok(&[1e6]), Applied));
    c.push(case("gain map: a gain just past 1e6", 9, ok(&[f32::from_bits(1e6f32.to_bits() + 1)]), Refused));
    c.push(case("gain map: a negative gain", 9, ok(&[-2.0]), Applied));
    c.push(case(
        "gain map: plane 5 of u32::MAX, pitch 0",
        9,
        gm([0, 0, 16, 32, 5, u32::MAX, 0, 0], 1, 1, [1.0, 1.0], [0.0, 0.0], 1, &[1.0]),
        Applied,
    ));
    // DeltaPerRow, DeltaPerColumn, ScalePerRow, ScalePerColumn (10..=13)
    for (id, name) in [(10, "delta per row"), (11, "delta per column"), (12, "scale per row"), (13, "scale per column")] {
        let v = |a: [u32; 8], n: u32, values: &[f32]| cat(&[&area(a), &u(&[n]), &f(values)]);
        c.push(case(&format!("{name}: valid"), id, v(FULL, 2, &[1.0, 1.0]), Applied));
        c.push(case(&format!("{name}: no values"), id, v(FULL, 0, &[]), Applied));
        c.push(case(&format!("{name}: count u32::MAX"), id, v(FULL, u32::MAX, &[1.0]), Refused));
        c.push(case(&format!("{name}: two declared, one present"), id, v(FULL, 2, &[1.0]), Refused));
        c.push(case(&format!("{name}: NaN"), id, v(FULL, 1, &[f32::NAN]), Refused));
        c.push(case(&format!("{name}: infinity"), id, v(FULL, 1, &[f32::INFINITY]), Refused));
        c.push(case(&format!("{name}: 1e6, the largest accepted"), id, v(FULL, 1, &[1e6]), Applied));
        c.push(case(&format!("{name}: just past 1e6"), id, v(FULL, 1, &[f32::from_bits(1e6f32.to_bits() + 1)]), Refused));
        c.push(case(
            &format!("{name}: an area out to u32::MAX on a u32::MAX pitch"),
            id,
            v([0, 0, u32::MAX, u32::MAX, 0, 1, u32::MAX, u32::MAX], 1, &[1.0]),
            Applied,
        ));
    }
    // ids this reader has no variant for, and a known id with flags
    c.push(case("unknown id with garbage", 0xdead, vec![0xff; 40], Unrecognised));
    c.push(case("id 0", 0, vec![], Unrecognised));
    c.push(case("id u32::MAX", u32::MAX, vec![1, 2, 3], Unrecognised));
    c.push(Case { flags: 1, ..case("unknown id flagged optional", 0xbeef, vec![1], Unrecognised) });
    c.push(Case { flags: u32::MAX, ..case("a known id with every flag bit set", 13, cat(&[&area(FULL), &u(&[1]), &f(&[1.0])]), Applied) });
    c.push(Case { flags: 1, ..case("a refused known opcode flagged optional", 7, table(FULL, 0, 0), Refused) });
    c
}

/// Opcode lists with every shape of damage a hostile or broken writer can give a parameter block, through the real reader
/// (`decode`, `normalized`, `develop`, a binned `develop`), in each of the three lists: the file still opens, nothing panics,
/// every sample stays finite, the opcode is read or refused as the table says, and the opcodes either side of it (the real
/// writer's) read back exactly as they were written (the list is framed by sizes, so a bad block cannot shift the next
/// one). The refusal of a known opcode is a counted `Malformed` in the summary, not a silent drop.
#[test]
fn hostile_opcode_blocks_never_panic_and_leave_their_neighbours_alone() {
    let cases = hostile_cases();
    assert!(cases.len() > 100, "{} cases", cases.len());
    for tag in LIST_TAGS {
        for Case { what, id, flags, params, verdict } in &cases {
            let what = format!("{what} (list tag {tag})");
            let blob = list(3, &[&written(&good_a()), &frame(*id, *flags, params), &written(&good_b())]);
            let img = decode_and_apply(&dng_with_blobs(&[(tag, blob)]), &what);
            let read = match tag {
                t if t == LIST_TAGS[0] => &img.opcodes.list1,
                t if t == LIST_TAGS[1] => &img.opcodes.list2,
                _ => &img.opcodes.list3,
            };
            assert_eq!(read.len(), 3, "{what}: three opcodes read");
            assert_eq!((&read[0], &read[2]), (&good_a(), &good_b()), "{what}: the opcodes around it are as written");
            assert_eq!(read[1].id(), *id, "{what}: the opcode keeps its id");
            let s = img.opcodes.summary();
            let optional = flags & 1 != 0;
            // (a refused or unrecognised opcode is the counted kind its flag bit 0 says; a known one that is not
            // implemented keeps no flags)
            let want = match verdict {
                Verdict::Applied => (3, 0, 0, 0, 0),
                Verdict::NotImplemented => (2, 1, 0, 0, 0),
                Verdict::Refused if optional => (2, 0, 0, 1, 0),
                Verdict::Refused => (2, 0, 0, 0, 1),
                Verdict::Unrecognised if optional => (2, 0, 1, 0, 0),
                Verdict::Unrecognised => (2, 0, 0, 1, 0),
            };
            // (applied, not implemented, unrecognised optional, malformed optional, malformed mandatory), and for an
            // unrecognised mandatory one the pair below
            let got = (s.applied, s.not_implemented, s.unrecognised_optional, s.malformed_optional, s.malformed_mandatory);
            if matches!(verdict, Verdict::Unrecognised) && !optional {
                assert_eq!((s.applied, s.unrecognised_mandatory, s.unread), (2, 1, 0), "{what}: {s:?}");
            } else {
                assert_eq!((got, s.unread, s.unrecognised_mandatory), (want, 0, 0), "{what}: {s:?}");
            }
            assert_eq!(read[1].is_applied(), *verdict == Verdict::Applied, "{what}");
        }
    }
}

/// The damaged framings of an opcode list the next two tests read (each in all three lists): `(what, blob, opcodes read,
/// opcodes counted unread)`. A declared count that is not the opcodes present, a size past the data, a header cut short, a count
/// past the 4096 a list reads (4095, 4096 the most, 4097 one past it), no count at all, bytes after the list.
fn framing_cases() -> Vec<(&'static str, Vec<u8>, usize, usize)> {
    let (a, b) = (written(&good_a()), written(&good_b()));
    let many: Vec<u8> = (0..4100).flat_map(|_| a.iter().copied()).collect();
    vec![
        ("no bytes", vec![], 0, 0),
        ("two bytes, no count", vec![0, 1], 0, 0),
        ("a count of zero", list(0, &[]), 0, 0),
        ("a count of one and no opcode", list(1, &[]), 0, 1),
        ("a count of u32::MAX and one opcode", list(u32::MAX, &[&a]), 1, u32::MAX as usize - 1),
        ("a count smaller than the opcodes present", list(1, &[&a, &b]), 1, 0),
        ("a count of three and two opcodes", list(3, &[&a, &b]), 2, 1),
        ("a header cut after three words", list(2, &[&a, &frame(1, 0, &[])[..12]]), 1, 1),
        ("a header cut after one byte", list(2, &[&a, &[0]]), 1, 1),
        ("a size past the data", list(3, &[&a, &cat(&[&u(&[7, 0, 0, 1000]), &[1, 2, 3, 4]]), &b]), 1, 2),
        ("a size of u32::MAX", list(2, &[&a, &cat(&[&u(&[7, 0, 0, u32::MAX]), &[1]])]), 1, 1),
        ("a size one past the data", list(2, &[&a, &cat(&[&u(&[0xdead, 0, 0, 5]), &[1, 2, 3, 4]])]), 1, 1),
        ("a size exactly the data", list(2, &[&a, &cat(&[&u(&[0xdead, 0, 0, 4]), &[1, 2, 3, 4]])]), 2, 0),
        ("bytes after the list", cat(&[&list(1, &[&a]), &[0xff; 64]]), 1, 0),
        ("4100 opcodes declared as 5000: the cap of 4096", cat(&[&u(&[5000]), &many]), 4096, 904),
        ("4097 opcodes declared and present: one past the cap", cat(&[&u(&[4097]), &many[..4097 * a.len()]]), 4096, 1),
        ("4096 opcodes declared as 4096, the most", cat(&[&u(&[4096]), &many[..4096 * a.len()]]), 4096, 0),
        ("4095 opcodes declared as 4095, one below it", cat(&[&u(&[4095]), &many[..4095 * a.len()]]), 4095, 0),
    ]
}

/// The list's own framing, damaged: what is read is what the sizes make whole, and what a declared list did not deliver is
/// counted in `unread` (and in the summary's `left_out`), never lost silently; the file always opens.
#[test]
fn damaged_opcode_list_framing_is_counted_and_never_panics() {
    for tag in LIST_TAGS {
        for (what, blob, read_n, unread) in &framing_cases() {
            let what = format!("{what} (list tag {tag})");
            let img = decode_and_apply(&dng_with_blobs(&[(tag, blob.clone())]), &what);
            let read = match tag {
                t if t == LIST_TAGS[0] => &img.opcodes.list1,
                t if t == LIST_TAGS[1] => &img.opcodes.list2,
                _ => &img.opcodes.list3,
            };
            assert_eq!((read.len(), img.opcodes.unread), (*read_n, *unread), "{what}");
            let s = img.opcodes.summary();
            assert_eq!((s.unread, s.mandatory_left_out() >= *unread), (*unread, true), "{what}: {s:?}");
            if *read_n > 0 {
                assert_eq!(read[0], good_a(), "{what}: the opcode before the damage is read");
            }
        }
    }
}

/// A file whose opcode lists were not read whole cannot be written as a DNG: every damaged framing above that leaves opcodes
/// unread is refused by every compression that carries the lists, with the count the reader had (`RawError::OpcodesUnread`),
/// and one that read everything is written. The boundary is the first unread opcode: 4095 and 4096 declared are written, 4097
/// is refused with one unread. The lossy compression carries no list and writes them all.
#[test]
fn a_dng_is_not_written_from_opcode_lists_the_reader_did_not_read_whole() {
    let compressions = [DngCompression::Uncompressed, DngCompression::Lj92 { tile: 16 }, DngCompression::Deflate { tile: 16, half: false }];
    for tag in LIST_TAGS {
        for (what, blob, _, unread) in &framing_cases() {
            let what = format!("{what} (list tag {tag})");
            let img = decode_and_apply(&dng_with_blobs(&[(tag, blob.clone())]), &what);
            assert_eq!(img.opcodes.unread, *unread, "{what}");
            for compression in compressions {
                let written = lcc_raw::write_dng(&img, &DngWriteOptions { compression, ..Default::default() });
                match (unread, written) {
                    (0, Ok(bytes)) => {
                        let back = lcc_raw::decode(&bytes).unwrap_or_else(|e| panic!("{what} {compression:?}: {e}"));
                        assert_eq!(back.opcodes.unread, 0, "{what} {compression:?}");
                    }
                    (n, Err(lcc_raw::RawError::OpcodesUnread { unread })) if *n > 0 => assert_eq!(unread, *n, "{what} {compression:?}"),
                    (n, other) => panic!("{what} {compression:?}: {n} unread, got {:?}", other.map(|b| b.len())),
                }
            }
            // the lossy picture has the opcodes that were read baked in and writes no list
            let lossy = DngCompression::LossyJpeg { tile: 16, quality: 90, long_edge: None };
            let bytes = lcc_raw::write_dng(&img, &DngWriteOptions { compression: lossy, ..Default::default() })
                .unwrap_or_else(|e| panic!("{what}: the lossy compression carries no opcode list: {e}"));
            assert_eq!(lcc_raw::decode(&bytes).unwrap().opcodes.unread, 0, "{what}");
        }
    }
}

/// Opcode header words through a file and back: every opcode, `WarpRectilinear2` and an opcode this reader has no variant for
/// alike, keeps all 32 flag bits, its version word (whatever it holds: a later specification's, zero, all ones) and its
/// parameter bytes as they were, nothing about them stops the decode or the develop, and the file written from it reads back
/// the same.
#[test]
fn opcode_header_words_survive_the_file_round_trip() {
    let one = wr2_params(1, &[wr2_set(0.0, 1.0)], [0.5, 0.5], 0);
    for version in [0x0103_0000u32, 0x0106_0000, 0x0108_0000, 0x0200_0000, 0, u32::MAX] {
        for flags in [0u32, 1, 2, 3, 0x8000_0000, 0x8000_0001, u32::MAX] {
            let blob = list(2, &[&frame_versioned(14, version, flags, &one), &frame_versioned(0xcafe, version, flags, &[1, 2, 3])]);
            let what = format!("version {version:#x}, flags {flags:#x}");
            let img = decode_and_apply(&dng_with_blobs(&[(LIST_TAGS[2], blob)]), &what);
            let read = &img.opcodes.list3;
            assert!(matches!(read[0], Opcode::WarpRectilinear2 { .. }), "{what}: {:?}", read[0]);
            assert_eq!((read[0].header().flags(), read[0].version_word()), (flags, version), "{what}");
            assert_eq!(read[0].is_optional(), flags & 1 != 0, "{what}");
            let unknown = Opcode::Unknown { id: 0xcafe, params: vec![1, 2, 3], header: OpcodeHeader::read(0xcafe, version, flags) };
            assert_eq!(read[1], unknown, "{what}: kept whole");
            let back = lcc_raw::decode(&lcc_raw::write_dng(&img, &DngWriteOptions::default()).unwrap()).unwrap();
            assert_eq!(back.opcodes.list3, img.opcodes.list3, "{what}: the file written from it reads back the same");
        }
    }
}
