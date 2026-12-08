//! A body's pixel map and the crop modes of its camera, through the real entry points: the decode-time repair
//! (`files::decode_repaired`), the learning commands (`camera.pixelMap.rebuild` / `learn`), dark frames
//! (`camera.pixelMap.calibrate`) and `photo.pixelDefects`.
//!
//! Nikon's crop modes store different parts of one sensor, and two of them can store the same number of pixels at
//! different places. The fixtures are NEF files whose maker note says where the stored frame sits (`0x001b`, the
//! tag `lcc_raw::read_sensor_window` reads), written here with the TIFF writer: the same stored size, the same body (named by
//! the file name), three different places.

use lcc_tiff::tags::{self as t, compression, photometric};
use lcc_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value};
use serde_json::{Value as Json, json};

use crate::Session;
use crate::sensor_maps::{self, Half, Place};
use crate::tests_xmp::temp_dir;

const W: usize = 96;
const H: usize = 64;
/// The full sensor the fixtures' frames sit on.
const SENSOR: [usize; 2] = [200, 100];
/// Three crop modes of one stored size: B differs from A on x only, C on y only.
const A: [usize; 2] = [20, 0];
const B: [usize; 2] = [40, 0];
const C: [usize; 2] = [20, 30];
/// A hot sample above what the body's map learns (0.04 of the range) and under what one photo corrects (0.056).
const FAINT: (usize, usize, f32) = (50, 20, 0.053);

/// The mosaic of an uncompressed 16-bit NEF (black 0, white 65535): a smooth ramp with noise, `hot` samples raised by
/// `add` of the range.
fn mosaic16(seed: u64, hot: &[(usize, usize, f32)]) -> Vec<u16> {
    let mut data: Vec<u16> = crate::tests_sensor::mosaic(W, H, seed, &[]).into_iter().map(|v| v.saturating_mul(4)).collect();
    for &(x, y, add) in hot {
        if let Some(v) = data.get_mut(y * W + x) {
            *v = (f32::from(*v) + add * 65535.0).min(65535.0) as u16;
        }
    }
    data
}

/// A Nikon NEF of `data` (`W` x `H` samples) taken at `minute` past ten on 2026-09-27, whose maker note says the stored
/// frame starts at `origin` on the `SENSOR` sized sensor (`None`: the maker note says nothing).
fn nikon_nef(data: &[u16], minute: u32, origin: Option<[usize; 2]>) -> Vec<u8> {
    // [mode, sensor width, sensor height, stored width, stored height, x, y]
    nikon_nef_stating(data, minute, origin.map(|[x, y]| vec![3, SENSOR[0] as u16, SENSOR[1] as u16, W as u16, H as u16, x as u16, y as u16]))
}

/// [`nikon_nef`] with the maker note's `0x001b` tag written as `window` says (`None`: no tag), whatever it holds: a window of
/// another size than the stored frame, or values that describe no window.
fn nikon_nef_stating(data: &[u16], minute: u32, window: Option<Vec<u16>>) -> Vec<u8> {
    let order = ByteOrder::Big;
    let mut raw = IfdBuilder::new();
    raw.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
    raw.set(t::IMAGE_WIDTH, Value::Long(vec![W as u32]));
    raw.set(t::IMAGE_LENGTH, Value::Long(vec![H as u32]));
    raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
    raw.set(t::COMPRESSION, Value::Short(vec![compression::NONE]));
    raw.set(t::PHOTOMETRIC, Value::Short(vec![photometric::CFA]));
    raw.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
    raw.set(t::CFA_PATTERN_EP, Value::Byte(vec![2, 1, 1, 0]));
    raw.set_image(ImageData::Strips { rows_per_strip: H as u32, strips: vec![data.iter().flat_map(|v| v.to_be_bytes()).collect()] });
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(t::MAKE, Value::Ascii("NIKON CORPORATION".into()));
    ifd0.set(t::MODEL, Value::Ascii("NIKON Z 7".into()));
    let mut exif = IfdBuilder::new();
    exif.set(t::DATE_TIME_ORIGINAL, Value::Ascii(format!("2026:09:27 {:02}:{:02}:00", 10 + minute / 60, minute % 60)));
    if let Some(values) = window {
        let mut mn = IfdBuilder::new();
        mn.set(0x001b, Value::Short(values));
        let mut note = b"Nikon\0\x02\x10\0\0".to_vec();
        note.extend(TiffWriter::new(order, false).write(&[mn]).unwrap());
        exif.set(t::MAKER_NOTE, Value::Undefined(note));
    }
    ifd0.set_child(t::EXIF_IFD, exif);
    ifd0.add_sub_ifd(raw);
    TiffWriter::new(order, false).write(&[ifd0]).unwrap()
}

/// A three-samples-a-pixel (linear) DNG named like the body's files, with a hot sample at (41, 30) in the green channel.
fn linear_dng(seed: u64) -> Vec<u8> {
    use lcc_raw::{BlackLevel, ColorData, OpcodeLists, Orientation, RawData, RawFormat, RawImage, Rect};
    let mut data: Vec<u16> = crate::tests_sensor::mosaic(W, H, seed, &[]).into_iter().flat_map(|v| [v, v, v]).collect();
    if let Some(v) = data.get_mut((30 * W + 41) * 3 + 1) {
        *v = 15_000;
    }
    let raw = RawImage {
        format: RawFormat::Dng,
        width: W,
        height: H,
        cpp: 3,
        data: RawData::U16(data),
        cfa: None,
        bits: 14,
        black: BlackLevel::uniform(256.0),
        white: vec![16000.0],
        active_area: Rect::new(0, 0, W, H),
        crop: Rect::new(0, 0, W, H),
        orientation: Orientation::Normal,
        color: ColorData::default(),
        wb_multipliers: None,
        linearized: false,
        opcodes: OpcodeLists::default(),
        metadata: crate::tests_sensor::meta(0, None),
        lens_metadata: Default::default(),
        pixel_aspect: 1.0,
    };
    lcc_raw::write_dng(&raw, &Default::default()).unwrap()
}

/// What decoding `bytes` as the file `name` (the body goes by it) does, as the plain development and the denoiser's input
/// do: the repaired mosaic and what the repair reports.
fn decode(bytes: &[u8], name: &str) -> (lcc_raw::RawImage, lcc_pipeline::PixelRepair) {
    // (the outlier pass is off: it would replace the faint samples the maps are about, whatever the maps say)
    let repair = crate::files::MosaicRepair { outliers: false, ..Default::default() };
    crate::files::decode_repaired(bytes, &format!("/photos/{name}"), &repair).unwrap()
}

fn sample(raw: &lcc_raw::RawImage, x: usize, y: usize) -> u16 {
    match &raw.data {
        lcc_raw::RawData::U16(v) => v[y * raw.width + x],
        _ => panic!("not 16-bit samples"),
    }
}

/// The first photo of each mode, to check what a decode leaves of the faint sample.
fn faint_sample(bytes: &[u8]) -> u16 {
    sample(&lcc_raw::decode(bytes).unwrap(), FAINT.0, FAINT.1)
}

/// The decode-time repair: a body's confirmed pixel is applied to its own crop mode's files and to no other's, and the
/// photos of the other modes teach the map nothing. Dropping the place lookup from the repair (`repair_decoded`)
/// makes the other modes' files corrected at the wrong photosites and added to the map.
#[test]
fn decoding_applies_a_bodys_pixels_to_its_own_crop_mode_only() {
    let _maps = sensor_maps::change_generation();
    let body = "file:C1";
    let _ = sensor_maps::clear(body, true, true);
    let name = |k: u32| format!("_C1_{k:04}.NEF");
    // the fixture states its place (and the lookup reads it back)
    let probe = nikon_nef(&mosaic16(1, &[]), 0, Some(A));
    let raw = lcc_raw::decode(&probe).unwrap();
    assert_eq!(crate::files::window_place(&raw, &probe), Place::At(A), "the maker note is read as the origin of the active area");
    assert_eq!(
        crate::files::window_place(&lcc_raw::decode(&nikon_nef(&mosaic16(1, &[]), 0, None)).unwrap(), &nikon_nef(&mosaic16(1, &[]), 0, None)),
        Place::Unstated
    );
    // photos in mode A, three capture periods or more apart: the map confirms the faint sample after the third that shows it
    // (whether one shows it depends on its noise, so the test goes by what the map holds)
    let mut reports = Vec::new();
    for (k, minute) in [0u32, 25, 50, 75, 100, 125].into_iter().enumerate() {
        let bytes = nikon_nef(&mosaic16(10 + k as u64, &[FAINT]), minute, Some(A));
        let (raw, px) = decode(&bytes, &name(k as u32));
        assert_eq!((px.body.as_deref(), px.origin), (Some(body), Some(A)), "{px:?}");
        reports.push((px.from_map, sample(&raw, FAINT.0, FAINT.1) != faint_sample(&bytes)));
    }
    let first = reports.iter().position(|r| r.0 == 1).expect("the map confirms the faint sample");
    assert!((2..=4).contains(&first), "not before the third photo, and soon after: {reports:?}");
    assert!(reports.iter().enumerate().all(|(k, r)| *r == if k < first { (0, false) } else { (1, true) }), "corrected from then on: {reports:?}");
    let m = sensor_maps::get(body).unwrap();
    assert_eq!((m.origin, m.photos, m.fixes().len()), (Some(A), 6, 1));
    // the same stored size at another place on the sensor (B: x differs; C: only y differs), same body, same faint sample
    for (k, origin) in [(10u32, B), (11, C)] {
        let bytes = nikon_nef(&mosaic16(100 + u64::from(k), &[FAINT]), 100 + k, Some(origin));
        let (raw, px) = decode(&bytes, &name(k));
        assert_eq!((px.origin, px.from_map, px.map_refusal), (Some(origin), 0, Some("otherPlace")), "{origin:?}");
        assert_eq!(sample(&raw, FAINT.0, FAINT.1), faint_sample(&bytes), "the other crop's photosite is left as it was: {origin:?}");
    }
    let m = sensor_maps::get(body).unwrap();
    assert_eq!((m.origin, m.photos), (Some(A), 6), "and they taught the map nothing");
    // a file of this mode is still served, and one that states no place is matched by size alone
    let bytes = nikon_nef(&mosaic16(200, &[FAINT]), 200, Some(A));
    let (raw, px) = decode(&bytes, &name(12));
    assert_eq!((px.from_map, px.map_refusal), (1, None));
    assert_ne!(sample(&raw, FAINT.0, FAINT.1), faint_sample(&bytes));
    let (_, px) = decode(&nikon_nef(&mosaic16(201, &[FAINT]), 210, None), &name(13));
    assert_eq!((px.origin, px.from_map), (None, 1), "no place stated: matched by size");
    sensor_maps::clear(body, true, true).unwrap();
}

/// A file whose maker note states a window that is not its frame's, or one that describes no window, is [`Place::Unplaced`]:
/// no body's map is applied to it (the other crop mode's photosites would be repaired) and it teaches no map anything,
/// through the decode-time repair, `photo.pixelDefects` and the learning commands; a file that states nothing is still
/// matched by size. Reading the window as "unknown, matches any" (the old reading) repairs the wrong photosites and adds the
/// photo to the map.
#[test]
fn a_file_whose_window_is_not_its_frame_is_unplaced_and_no_map_serves_it_or_learns_from_it() {
    let _maps = sensor_maps::change_generation();
    let body = "file:C5";
    let _ = sensor_maps::clear(body, true, true);
    let name = |k: u32| format!("_C5_{k:04}.NEF");
    // the body's map, learnt in mode A
    for (k, minute) in [0u32, 25, 50, 75, 100, 125].into_iter().enumerate() {
        decode(&nikon_nef(&mosaic16(10 + k as u64, &[FAINT]), minute, Some(A)), &name(k as u32));
    }
    let learnt = sensor_maps::get(body).unwrap();
    assert_eq!((learnt.origin, learnt.photos, learnt.fixes().len()), (Some(A), 6, 1));
    let stored = |x: u16, y: u16| [3, SENSOR[0] as u16, SENSOR[1] as u16, W as u16, H as u16, x, y];
    // what the files state: a window of another size than the stored frame (narrower, taller, the whole sensor), and values
    // that describe no window (past the sensor's edge, no width, too few numbers, one too many)
    let unplaced: Vec<(&str, Vec<u16>)> = vec![
        ("narrower", vec![3, SENSOR[0] as u16, SENSOR[1] as u16, W as u16 - 2, H as u16, 20, 0]),
        ("taller", vec![3, SENSOR[0] as u16, SENSOR[1] as u16, W as u16, H as u16 + 1, 20, 0]),
        ("the whole sensor", vec![11, SENSOR[0] as u16, SENSOR[1] as u16, SENSOR[0] as u16, SENSOR[1] as u16, 0, 0]),
        ("past the sensor", stored(SENSOR[0] as u16, 0).to_vec()),
        ("no width", vec![3, SENSOR[0] as u16, SENSOR[1] as u16, 0, H as u16, 20, 0]),
        ("too few numbers", vec![3, SENSOR[0] as u16, SENSOR[1] as u16]),
        ("too many numbers", {
            let mut v = stored(20, 0).to_vec();
            v.push(7);
            v
        }),
    ];
    for (k, (what, window)) in unplaced.iter().enumerate() {
        let bytes = nikon_nef_stating(&mosaic16(300 + k as u64, &[FAINT]), 200 + k as u32, Some(window.clone()));
        let (raw, px) = decode(&bytes, &name(20 + k as u32));
        assert!(px.unplaced && px.origin.is_none(), "{what}: {px:?}");
        assert_eq!((px.from_map, px.map_refusal), (0, Some("unplacedFrame")), "{what}: {px:?}");
        assert_eq!(sample(&raw, FAINT.0, FAINT.1), faint_sample(&bytes), "{what}: the map's photosite is left as it was");
    }
    let after = sensor_maps::get(body).unwrap();
    assert_eq!((after.origin, after.photos, after.fixes().len()), (Some(A), 6, 1), "and they taught the map nothing");
    // a file that states nothing is matched by size, as before; one of this mode is served
    let (_, px) = decode(&nikon_nef(&mosaic16(400, &[FAINT]), 300, None), &name(40));
    assert_eq!((px.unplaced, px.from_map, px.map_refusal), (false, 1, None), "{px:?}");
    let (_, px) = decode(&nikon_nef(&mosaic16(401, &[FAINT]), 310, Some(A)), &name(41));
    assert_eq!((px.unplaced, px.from_map, px.map_refusal), (false, 1, None), "{px:?}");
    // the commands read the same: `photo.pixelDefects` and the learning commands
    let photos_before = sensor_maps::get(body).unwrap().photos;
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for (k, (_, window)) in unplaced.iter().enumerate() {
        files.push((name(60 + k as u32), nikon_nef_stating(&mosaic16(500 + k as u64, &[FAINT]), 400 + k as u32, Some(window.clone()))));
    }
    let (mut s, _dir) = session_with("sensor-crop-unplaced", &files);
    for (n, _) in &files {
        let r = s.execute("photo.pixelDefects", &json!({"id": id_of(&s, n)})).unwrap();
        assert_eq!((r["fromMapCount"].clone(), r["mapRefusal"].clone()), (json!(0), json!("unplacedFrame")), "{n}: {r}");
    }
    let ids: Vec<u64> = files.iter().map(|(n, _)| id_of(&s, n)).collect();
    let job = s.execute("camera.pixelMap.learn", &json!({"ids": ids, "wait": true})).unwrap();
    assert_eq!((job["counted"].clone(), job["refused"].clone()), (json!(0), json!({"unplacedFrame": unplaced.len()})), "{job}");
    assert!(job["refusedNotes"].to_string().contains("not known"), "{job}");
    assert_eq!(sensor_maps::get(body).unwrap().photos, photos_before, "learning from them added nothing");
    // an unplaced file does not give an unplaced map its place either: a map that has none stays without
    sensor_maps::clear(body, true, true).unwrap();
    let (_, px) = decode(&nikon_nef_stating(&mosaic16(600, &[FAINT]), 500, Some(unplaced[0].1.clone())), &name(80));
    assert_eq!(px.map_refusal, Some("unplacedFrame"), "the photo is told as unplaced even where there is no map to refuse it");
    let m = sensor_maps::get(body);
    assert!(m.is_none_or(|m| (m.photos, m.origin, m.pixels.len()) == (0, None, 0)), "an unplaced photo is not counted, and gives no place");
    sensor_maps::clear(body, true, true).unwrap();
}

/// Import `files` (name, bytes) into a session.
fn session_with(tag: &str, files: &[(String, Vec<u8>)]) -> (Session, lcc_testkit::TempDir) {
    let dir = temp_dir(tag);
    let mut paths = Vec::new();
    for (name, bytes) in files {
        std::fs::write(dir.join(name), bytes).unwrap();
        paths.push(dir.join(name).to_string_lossy().into_owned());
    }
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": paths})).unwrap();
    (s, dir)
}

fn id_of(s: &Session, name: &str) -> u64 {
    s.catalog.photos().find(|p| p.file_name == name).unwrap_or_else(|| panic!("{name} was not imported")).id.0
}

/// A mosaic file of mode `origin`, named like the body's files, seed `k`.
fn mode_file(prefix: &str, k: u32, minute: u32, origin: [usize; 2]) -> (String, Vec<u8>) {
    (format!("_{prefix}_{k:04}.NEF"), nikon_nef(&mosaic16(500 + u64::from(k), &[FAINT]), minute, Some(origin)))
}

/// The rebuild reads a list oldest first and the first photo the map takes decides its place: photos of another crop mode
/// are refused and counted by reason in the job's output, only the deciding mode's photos are in the map, the body is not
/// reported as mapped for a photo that taught it nothing, and rebuilding from photos of another mode starts a map there
/// (clearing the pixels forgets the place). Dropping the origin lookup from the learning command makes every mode's photos
/// count; keeping the old place across a rebuild makes the second one refuse every photo.
#[test]
fn a_rebuild_learns_the_first_crop_mode_and_counts_the_refused_photos() {
    let _maps = sensor_maps::change_generation();
    let body = "file:C2";
    let _ = sensor_maps::clear(body, true, true);
    // A at 10:00, 10:25 and 10:50; B at 10:12 and 10:37 (between them)
    let files = vec![
        mode_file("C2", 0, 0, A),
        mode_file("C2", 1, 12, B),
        mode_file("C2", 2, 25, A),
        mode_file("C2", 3, 37, B),
        mode_file("C2", 4, 50, A),
        ("_C2_0005.dng".to_string(), linear_dng(9)),
    ];
    let (mut s, _dir) = session_with("sensor-crop-rebuild", &files);
    let ids: Vec<u64> = files.iter().map(|(n, _)| id_of(&s, n)).collect();
    assert!(s.catalog.photos().all(|p| p.captured.is_some() || p.file_name.ends_with(".dng")), "the capture times are read");
    let job = s.execute("camera.pixelMap.rebuild", &json!({"ids": ids, "wait": true})).unwrap();
    assert_eq!(job["failed"], 0, "{job}");
    assert_eq!((job["counted"].clone(), job["alreadyCounted"].clone()), (json!(3), json!(0)), "{job}");
    assert_eq!(job["refused"], json!({"otherPlace": 2, "threeSamples": 1}), "{job}");
    assert_eq!(job["bodies"], json!([body]));
    let notes = job["refusedNotes"].to_string();
    assert!(notes.contains("another crop mode") && notes.contains("three samples"), "{notes}");
    let m = sensor_maps::get(body).unwrap();
    assert_eq!((m.origin, m.photos, m.fixes().len()), (Some(A), 3, 1), "only the first mode's photos are in the map");
    let status = s.execute("camera.pixelMap.status", &json!({"body": body})).unwrap();
    assert_eq!(status["bodies"][0]["origin"], json!(A), "the status shows the map's place: {status}");

    // `learn` (no clear) refuses the other mode again, and counts the photos it has seen already
    let b_ids: Vec<u64> = [1usize, 3].iter().map(|&i| ids[i]).collect();
    let job = s.execute("camera.pixelMap.learn", &json!({"ids": b_ids, "wait": true})).unwrap();
    assert_eq!((job["counted"].clone(), job["refused"].clone(), job["bodies"].clone()), (json!(0), json!({"otherPlace": 2}), json!([])), "{job}");
    let a_ids: Vec<u64> = [0usize, 2].iter().map(|&i| ids[i]).collect();
    let job = s.execute("camera.pixelMap.learn", &json!({"ids": a_ids, "wait": true})).unwrap();
    assert_eq!((job["counted"].clone(), job["alreadyCounted"].clone(), job["refused"].clone()), (json!(0), json!(2), json!({})), "{job}");
    assert_eq!(sensor_maps::get(body).unwrap().photos, 3);

    // a rebuild from the other mode's photos decides the place again
    let job = s.execute("camera.pixelMap.rebuild", &json!({"ids": b_ids, "wait": true})).unwrap();
    assert_eq!((job["counted"].clone(), job["refused"].clone()), (json!(2), json!({})), "{job}");
    let m = sensor_maps::get(body).unwrap();
    assert_eq!((m.origin, m.photos, m.fixes().len()), (Some(B), 2, 0), "a rebuild re-decides the place from its photos");
    // and a rebuild over everything goes back to the first photo's mode, whichever lane gets there first
    for _ in 0..4 {
        let all: Vec<u64> = files.iter().map(|(n, _)| id_of(&s, n)).collect();
        let job = s.execute("camera.pixelMap.rebuild", &json!({"ids": all, "wait": true})).unwrap();
        assert_eq!(job["refused"], json!({"otherPlace": 2, "threeSamples": 1}), "{job}");
        assert_eq!(sensor_maps::get(body).unwrap().origin, Some(A));
    }
    // (the same list in the other order of capture: the earliest photo is B's)
    let late: Vec<(String, Vec<u8>)> =
        vec![mode_file("C3", 0, 0, B), mode_file("C3", 1, 12, A), mode_file("C3", 2, 25, B), mode_file("C3", 3, 37, A), mode_file("C3", 4, 50, B)];
    let (mut s2, _dir2) = session_with("sensor-crop-rebuild-b", &late);
    for _ in 0..4 {
        let ids: Vec<u64> = late.iter().map(|(n, _)| id_of(&s2, n)).collect();
        let job = s2.execute("camera.pixelMap.rebuild", &json!({"ids": ids, "wait": true})).unwrap();
        assert_eq!((job["counted"].clone(), job["refused"].clone()), (json!(3), json!({"otherPlace": 2})), "{job}");
        assert_eq!(sensor_maps::get("file:C3").map(|m| m.origin), Some(Some(B)), "the oldest photo decides");
    }
    sensor_maps::clear(body, true, true).unwrap();
    sensor_maps::clear("file:C3", true, true).unwrap();
}

/// `photo.pixelDefects` says what decoding the photo applies, for a mosaic of the map's place, of another place and of
/// three samples a pixel (which the decode never serves from a body's map): the same numbers the repair reports.
#[test]
fn pixel_defects_agrees_with_what_the_decode_applies() {
    let _maps = sensor_maps::change_generation();
    let body = "file:C4";
    let _ = sensor_maps::clear(body, true, true);
    let mut files: Vec<(String, Vec<u8>)> = (0..3).map(|k| mode_file("C4", k, 25 * k, A)).collect();
    files.push(mode_file("C4", 10, 100, B));
    files.push(mode_file("C4", 11, 110, A));
    files.push(("_C4_0020.dng".to_string(), linear_dng(21)));
    let (mut s, _dir) = session_with("sensor-crop-defects", &files);
    let learn: Vec<u64> = (0..3).map(|k| id_of(&s, &files[k].0)).collect();
    s.execute("camera.pixelMap.rebuild", &json!({"ids": learn, "wait": true})).unwrap();
    assert_eq!(sensor_maps::get(body).unwrap().fixes().len(), 1);
    let mut seen = Vec::new();
    for (name, bytes) in &files[3..] {
        let id = id_of(&s, name);
        let r = s.execute("photo.pixelDefects", &json!({"id": id})).unwrap();
        let (_, px) = decode(bytes, name);
        assert_eq!(r["fromMapCount"].as_u64(), Some(u64::from(px.from_map)), "{name}: {r} against {px:?}");
        assert_eq!(r["mapRefusal"].as_str(), px.map_refusal, "{name}: {r}");
        assert_eq!(r["origin"], json!(px.origin), "{name}");
        seen.push((r["fromMapCount"].clone(), r["mapRefusal"].clone()));
    }
    assert_eq!(
        seen,
        vec![(json!(0), json!("otherPlace")), (json!(1), Json::Null), (json!(0), json!("threeSamples"))],
        "another crop mode and a linear file get nothing from the map, a file of its own mode gets the pixel"
    );
    sensor_maps::clear(body, true, true).unwrap();
}

/// A dark frame is checked like a photo: one in another crop mode than the body's map, and one of three samples a pixel,
/// are skipped with their reasons in the result and add nothing; the first frame an unplaced map takes gives it its place.
/// Dropping the place or the three-sample check from `camera.pixelMap.calibrate` lets them into the body's map.
#[test]
fn calibrate_skips_dark_frames_the_map_cannot_take_and_says_why() {
    use lcc_raw::{BlackLevel, ColorData, OpcodeLists, Orientation, RawData, RawFormat, RawImage, Rect};
    let _maps = sensor_maps::change_generation();
    let body = "file:C5";
    let _ = sensor_maps::clear(body, true, true);
    // dark: samples a few counts over black; two hot ones
    let dark = |seed: u64, hot: &[(usize, usize)]| {
        let mut data: Vec<u16> = (0..W * H).map(|i| ((i as u64).wrapping_mul(2654435761).wrapping_add(seed) % 24) as u16).collect();
        for &(x, y) in hot {
            data[y * W + x] = 30_000;
        }
        data
    };
    let linear_dark = {
        let mut data: Vec<u16> = (0..W * H * 3).map(|i| 256 + ((i as u64).wrapping_mul(2654435761) % 12) as u16).collect();
        data[(30 * W + 41) * 3 + 1] = 12_000;
        let raw = RawImage {
            format: RawFormat::Dng,
            width: W,
            height: H,
            cpp: 3,
            data: RawData::U16(data),
            cfa: None,
            bits: 14,
            black: BlackLevel::uniform(256.0),
            white: vec![16000.0],
            active_area: Rect::new(0, 0, W, H),
            crop: Rect::new(0, 0, W, H),
            orientation: Orientation::Normal,
            color: ColorData::default(),
            wb_multipliers: None,
            linearized: false,
            opcodes: OpcodeLists::default(),
            metadata: crate::tests_sensor::meta(0, None),
            lens_metadata: Default::default(),
            pixel_aspect: 1.0,
        };
        lcc_raw::write_dng(&raw, &Default::default()).unwrap()
    };
    let dir = temp_dir("sensor-crop-calibrate");
    let write = |name: &str, bytes: Vec<u8>| {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p.to_string_lossy().into_owned()
    };
    let (a1, a2) = (
        write("_C5_0001.NEF", nikon_nef(&dark(1, &[(30, 20), (60, 40)]), 0, Some(A))),
        write("_C5_0002.NEF", nikon_nef(&dark(2, &[(30, 20), (70, 45)]), 5, Some(A))),
    );
    let (b1, b2) =
        (write("_C5_0003.NEF", nikon_nef(&dark(3, &[(10, 10)]), 10, Some(B))), write("_C5_0004.NEF", nikon_nef(&dark(4, &[(10, 12)]), 15, Some(C))));
    let lin = write("_C5_0005.dng", linear_dark);
    let mut s = Session::new().with_fs();
    // the first frame places the map; the same mode adds; the other modes and the linear file are skipped with reasons
    let r = s.execute("camera.pixelMap.calibrate", &json!({"paths": [a1, a2, b1, b2, lin]})).unwrap();
    let f = &r["frames"];
    assert_eq!((f[0]["hot"].clone(), f[0]["origin"].clone(), f[0]["body"].clone()), (json!(2), json!(A), json!(body)), "{r}");
    assert_eq!(f[1]["hot"], 2, "{r}");
    assert_eq!(
        (f[2]["skipped"].as_str(), f[3]["skipped"].as_str(), f[4]["skipped"].as_str()),
        (Some("otherPlace"), Some("otherPlace"), Some("threeSamples")),
        "{r}"
    );
    assert!(f[2]["reason"].as_str().is_some_and(|n| n.contains("another crop mode")), "{r}");
    assert!(f[4].get("error").is_none() && f[4]["reason"].as_str().is_some_and(|n| n.contains("three samples")), "{r}");
    assert_eq!(r["skipped"], json!({"otherPlace": 2, "threeSamples": 1}), "{r}");
    let m = sensor_maps::get(body).unwrap();
    assert_eq!((m.origin, m.fixes().len()), (Some(A), 3), "(30, 20) is in both frames; no pixel of the skipped ones is in the map");
    assert!(m.pixels.iter().all(|p| p.s == 0), "no sample of the linear file's green channel is in the map");
    // a map that took its place from photos refuses a dark frame of another place too, and one with no place takes the first
    sensor_maps::update(body, "", "NIKON Z 7", [W, H], Half::Pixels, None, |m| m.origin = None).unwrap();
    let r = s.execute("camera.pixelMap.calibrate", &json!({"paths": [b1]})).unwrap();
    assert_eq!(r["frames"][0]["hot"], 1, "{r}");
    assert_eq!(sensor_maps::get(body).unwrap().origin, Some(B));
    sensor_maps::clear(body, true, true).unwrap();
}

/// Sensor dust through the real commands: a photo whose file states a window that is not its frame's is no crop mode of the
/// body's dust map, so `camera.dustMap.rebuild` does not add it, and `spot.findDust` says why it did not use the map
/// (`MapUse::UnplacedFrame`), while a file of the map's own mode is used and one that states nothing is matched by size.
#[test]
fn dust_commands_treat_an_unplaced_file_as_no_crop_mode_of_the_map() {
    let _maps = sensor_maps::change_generation();
    let body = "file:C6";
    let _ = sensor_maps::clear(body, true, true);
    let wrong = vec![3, SENSOR[0] as u16, SENSOR[1] as u16, W as u16 - 2, H as u16, 20, 0];
    let files: Vec<(String, Vec<u8>)> = vec![
        ("_C6_0000.NEF".into(), nikon_nef(&mosaic16(700, &[]), 0, Some(A))),
        ("_C6_0001.NEF".into(), nikon_nef(&mosaic16(701, &[]), 30, Some(A))),
        ("_C6_0002.NEF".into(), nikon_nef_stating(&mosaic16(702, &[]), 60, Some(wrong))),
        ("_C6_0003.NEF".into(), nikon_nef(&mosaic16(703, &[]), 90, None)),
    ];
    let (mut s, _dir) = session_with("sensor-crop-dust-unplaced", &files);
    let ids: Vec<u64> = files.iter().map(|(n, _)| id_of(&s, n)).collect();
    let job = s.execute("camera.dustMap.rebuild", &json!({"ids": ids, "wait": true})).unwrap();
    assert_eq!(job["failed"], 0, "{job}");
    let m = sensor_maps::get(body).unwrap();
    assert_eq!(m.dust_origin, Some(A), "the first placed photo decides the dust map's place");
    assert_eq!(m.dust_photos, 3, "the two of its mode and the one that states nothing; not the unplaced one: {job}");
    let notes = job.to_string();
    assert!(notes.contains("not known"), "the job says why a photo was left out: {job}");
    // the finder on each: the unplaced one says it could not use the map
    let note_of = |s: &mut Session, id: u64| {
        s.execute("library.select", &json!({"ids": [id]})).unwrap();
        s.execute("spot.findDust", &json!({"add": false})).unwrap()
    };
    let r = note_of(&mut s, ids[2]);
    assert!(r["mapNote"].as_str().is_some_and(|n| n.contains("not known")), "{r}");
    let r = note_of(&mut s, ids[0]);
    assert!(r["mapNote"].is_null(), "a photo of the map's own mode is served: {r}");
    sensor_maps::clear(body, true, true).unwrap();
}

/// The decoder trims trailing masked columns off the active area (the D5100 and D7000 write 8; on a D7100 a dark right edge
/// is taken for them, 5 of 38 files in one catalog), but the maker note states the stored frame: the photo's place is the
/// frame's, whatever the trim, so one body's files do not flip between "placed" and `Unplaced` with their right edge.
/// A window that is neither the active area's nor the stored frame's, and an active area that does not lie inside the
/// frame, are still `Unplaced`. Dropping the stored-frame read makes the trimmed files unplaced (no map serves them);
/// dropping the `inside` check places a file whose active area is not in its frame.
#[test]
fn a_trimmed_active_area_inside_the_stated_frame_is_still_placed() {
    use lcc_raw::Rect;
    let probe = nikon_nef(&mosaic16(1, &[]), 0, Some(A));
    let place = |active: Rect, bytes: &[u8]| {
        let mut raw = lcc_raw::decode(bytes).unwrap();
        raw.active_area = active;
        crate::files::window_place(&raw, bytes)
    };
    // the untrimmed frame, and trims of the right edge, of the bottom edge, and of both (and one off the left edge too)
    for active in [
        Rect::new(0, 0, W, H),
        Rect::new(0, 0, W - 8, H),
        Rect::new(0, 0, W - 64, H),
        Rect::new(0, 0, W, H - 4),
        Rect::new(0, 0, W - 8, H - 4),
        Rect::new(2, 0, W - 10, H),
    ] {
        assert_eq!(place(active, &probe), Place::At(A), "the frame's origin, not the trim's: {active:?}");
    }
    // a file that states nothing is still unstated, trimmed or not
    let silent = nikon_nef(&mosaic16(1, &[]), 0, None);
    assert_eq!(place(Rect::new(0, 0, W - 8, H), &silent), Place::Unstated);
    // a window that is neither the (trimmed) active area's nor the stored frame's: the frame may be any crop mode
    let narrower = nikon_nef_stating(&mosaic16(1, &[]), 0, Some(vec![3, SENSOR[0] as u16, SENSOR[1] as u16, (W - 20) as u16, H as u16, 20, 0]));
    assert_eq!(place(Rect::new(0, 0, W - 8, H), &narrower), Place::Unplaced, "20 columns narrower than the frame, 8 trimmed");
    // ... and one equal to the trimmed active area's own size is the active area's window, as before
    let trimmed = nikon_nef_stating(&mosaic16(1, &[]), 0, Some(vec![3, SENSOR[0] as u16, SENSOR[1] as u16, (W - 8) as u16, H as u16, 20, 0]));
    assert_eq!(place(Rect::new(0, 0, W - 8, H), &trimmed), Place::At(A));
    // an active area that is not inside the stored frame says the file is not what the tag describes: no place
    for active in [Rect::new(0, 0, W + 2, H), Rect::new(0, 0, W, H + 1), Rect::new(4, 0, W - 2, H), Rect::new(0, 4, W, H - 2)] {
        assert_eq!(place(active, &probe), Place::Unplaced, "{active:?}");
    }
    // hostile numbers: sums that overflow are refused, not wrapped
    assert_eq!(place(Rect::new(usize::MAX, 0, 2, H), &probe), Place::Unplaced);
    assert_eq!(place(Rect::new(0, usize::MAX - 1, W, 4), &probe), Place::Unplaced);
}
