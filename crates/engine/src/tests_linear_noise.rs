//! The noise of merges stored as linear RGB (process V16's colour NR, `lcc_pipeline::sensor_noise::LinearSourceNoise`) as
//! the engine handles it: the decode measures it for an edit on V16 only, and for the merges whose making is known only;
//! nothing of it goes into the catalog; a smart preview carries it; and new Photo Merge results say what they are.

use std::sync::Arc;

use lcc_catalog::{Op, PhotoId};
use lcc_develop::{DevelopSettings, Process};
use lcc_geom::Orientation;
use lcc_pipeline::sensor_noise::{LinearSourceNoise, Resample, Structure};
use lcc_pipeline::{RenderRequest, SourceInfo};
use lcc_raster::Rgb32f;
use lcc_raw::linear_source::{LinearSource, MergeMarker, MergeResult, linear_source, photo_merge_software};
use lcc_raw::opcodes::{Opcode, OpcodeHeader};
use serde_json::json;

use crate::files::load_bytes_with;
use crate::media::{DecodedSource, LoadOptions};

/// The sensor noise the merges are made of (normalised units: black 0, white 1).
const A: f32 = 4e-4;
const B: f32 = 2e-6;

struct Rng(u64);

impl Rng {
    fn uniform(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    }
    fn normal(&mut self) -> f32 {
        let (u, v) = (self.uniform(), self.uniform());
        (-2.0 * u.ln()).sqrt() * (std::f32::consts::TAU * v).cos()
    }
}

fn scene(w: usize, h: usize) -> Rgb32f {
    Rgb32f::from_fn(w, h, |x, y| {
        let g = 0.05 + 0.4 * x as f32 / w as f32 + 0.05 * y as f32 / h as f32;
        [g * 0.5, g, g * 0.7]
    })
}

/// Camera RGB as a pixel-shift merge has it: every colour measured at every pixel, green twice.
fn shifted(w: usize, h: usize) -> Rgb32f {
    let mut rng = Rng(0x51f7);
    let mut img = scene(w, h);
    for p in &mut img.data {
        for (v, share) in p.iter_mut().zip([1.0, 0.5, 1.0]) {
            *v += rng.normal() * ((A * *v + B) * share).sqrt();
        }
    }
    img
}

fn camera() -> lcc_raw::ColorData {
    lcc_raw::ColorData {
        illuminant: [21, 0],
        color_matrix: [Some(lcc_color::Mat3([[0.7, 0.3, -0.1], [-0.35, 1.3, 0.1], [0.05, -0.2, 1.0]])), None],
        as_shot_neutral: Some([0.5, 1.0, 0.7]),
        ..Default::default()
    }
}

fn metadata() -> lcc_meta::Metadata {
    lcc_meta::Metadata {
        make: Some("Synthetic".into()),
        model: Some("Merge Test".into()),
        software: Some(photo_merge_software()),
        ..Default::default()
    }
}

/// A Photo Merge result; `marker`: as new ones are written (`None`: as those from before it).
fn photo_merge(samples: lcc_merge::DngSamples, lens: &[Opcode], orientation: Orientation, marker: Option<MergeResult>) -> Vec<u8> {
    let marker = marker.map(|result| MergeMarker { result, bayer: true, scale: 1.0 });
    let colour = lcc_merge::FrameColor::Camera(Box::new(camera()));
    lcc_merge::write_photo_merge_dng(&shifted(900, 700), &colour, orientation, &metadata(), 0.0, samples, lens, 0, marker.as_ref()).unwrap()
}

/// A pixel-shift merge: integer samples on the camera's scale and a provenance block.
fn pixel_shift(lens: &[Opcode]) -> Vec<u8> {
    let img = shifted(900, 700);
    let (black, white) = (1008.0f32, 16383.0f32);
    let raw = lcc_raw::RawImage {
        data: lcc_raw::RawData::U16(img.data.iter().flatten().map(|v| (black + v * (white - black)).round().clamp(0.0, 65535.0) as u16).collect()),
        black: lcc_raw::BlackLevel::uniform(black),
        white: vec![white],
        bits: 14,
        opcodes: lcc_raw::OpcodeLists { list3: lens.to_vec(), ..Default::default() },
        metadata: metadata(),
        ..lcc_raw::decode(&photo_merge(lcc_merge::DngSamples::U16, &[], Orientation::Normal, None)).unwrap()
    };
    let block =
        lcc_raw::merge_provenance::Provenance { engine: 1, shot_count: 16, reference: 1, scale: 2, window: None, frames: vec![], registration: None };
    let xmp = block.add_to_packet(&lcc_meta::write_xmp(&raw.metadata, None));
    lcc_raw::write_dng(&raw, &lcc_raw::DngWriteOptions { xmp: Some(xmp), ..Default::default() }).unwrap()
}

fn warp() -> Vec<Opcode> {
    vec![Opcode::WarpRectilinear { planes: vec![[0.96, 0.05, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: OpcodeHeader::OPTIONAL }]
}

fn edit(process: Process) -> DevelopSettings {
    let mut s = DevelopSettings::for_raw(5000.0, 0.0);
    s.process = process.version();
    s
}

/// [`edit`], `turned`: straightened and with a lens correction, so the geometry resamples the picture.
fn warped_edit(process: Process, turned: bool) -> DevelopSettings {
    let mut s = edit(process);
    if turned {
        s.crop.geometry.angle = 1.7;
        s.optics.distortion = 20.0;
    }
    s
}

fn decode(bytes: &[u8], edge: usize, process: Process) -> (Rgb32f, SourceInfo) {
    load_bytes_with(bytes, edge, LoadOptions::of(&edit(process))).unwrap()
}

fn noise_of(bytes: &[u8], edge: usize) -> Option<LinearSourceNoise> {
    let (_, info) = decode(bytes, edge, Process::V16);
    assert!(info.sensor_noise.is_none(), "a merge has no mosaic's noise");
    info.linear_noise.map(|n| (*n).clone())
}

/// A V16 decode measures a merge's noise on the stored full-size samples, at every size and whatever lens correction the
/// file has, and says how it developed them.
#[test]
fn a_v16_decode_measures_a_merges_noise_at_every_size_and_without_its_lens_correction() {
    let plain = pixel_shift(&[]);
    let n = noise_of(&plain, 2000).expect("a pixel-shift merge");
    assert_eq!((n.noise.structure, n.binned), (Structure::Independent, 1));
    for (c, share) in [1.0, 0.5, 1.0].into_iter().enumerate() {
        let r = n.noise.a[c] / (A * share);
        assert!((0.75..1.35).contains(&r), "channel {c}: {r} times the noise it was made with");
    }
    let small = noise_of(&plain, 200).unwrap();
    assert!(small.binned > 1, "a thumbnail is binned");
    assert_eq!(small.noise, n.noise, "the same measurement, whatever the size");
    let corrected = pixel_shift(&warp());
    let (_, info) = decode(&corrected, 2000, Process::V16);
    assert!(info.lens.is_some() || lcc_raw::probe_info(&corrected).unwrap().opcodes.list3.len() == 1, "the fixture has a lens correction");
    assert_eq!(noise_of(&corrected, 2000).unwrap().noise, n.noise, "measured before any lens correction");
    for (samples, result) in [
        (lcc_merge::DngSamples::Half, None),
        (lcc_merge::DngSamples::U16, None),
        (lcc_merge::DngSamples::Half, Some(MergeResult::HdrPanorama)),
        (lcc_merge::DngSamples::U16, Some(MergeResult::Panorama)),
    ] {
        let bytes = photo_merge(samples, &[], Orientation::Normal, result);
        let n = noise_of(&bytes, 2000).unwrap_or_else(|| panic!("{samples:?} {result:?}"));
        assert_eq!((n.noise.structure, n.binned), (Structure::DemosaicedWarped, 1));
        let fitted = noise_of(&bytes, 300).unwrap();
        assert_eq!((fitted.noise, fitted.binned), (n.noise, 1), "never binned");
        assert!(matches!(fitted.steps.as_slice(), [Resample::Resize { from: (900, 700), .. }]), "{:?}", fitted.steps);
    }
}

/// Focus stacks, merges of rendered photos and other programs' linear DNGs keep the noise measured on the render, and so
/// does every merge under V15 and before.
#[test]
fn sources_of_unknown_making_and_older_processes_measure_nothing() {
    use lcc_merge::DngSamples::{Half, U16};
    let other = {
        let meta = lcc_meta::Metadata { software: Some("Another Converter".into()), ..metadata() };
        let colour = lcc_merge::FrameColor::Camera(Box::new(camera()));
        lcc_merge::write_linear_dng(&shifted(900, 700), &colour, Orientation::Normal, &meta, 0.0, Half, &[], 0).unwrap()
    };
    let rendered = {
        let colour = lcc_merge::FrameColor::Linear { to_xyz_d50: lcc_color::bradford(lcc_color::D65, lcc_color::D50).mul(&lcc_color::SRGB.to_xyz()) };
        lcc_merge::write_linear_dng(&shifted(900, 700), &colour, Orientation::Normal, &metadata(), 0.0, Half, &[], 0).unwrap()
    };
    for (what, bytes) in [
        ("a focus stack with a marker", photo_merge(U16, &[], Orientation::Normal, Some(MergeResult::FocusStack))),
        ("an old focus stack with a lens correction", photo_merge(U16, &warp(), Orientation::Normal, None)),
        ("an old focus stack turned", photo_merge(U16, &[], Orientation::Rotate90, None)),
        ("another program's", other),
        ("a merge of rendered photos", rendered),
    ] {
        assert!(noise_of(&bytes, 2000).is_none(), "{what}");
        // and V16 renders it as V15 does
        let (a, ia) = decode(&bytes, 400, Process::V15);
        let (b, ib) = decode(&bytes, 400, Process::V16);
        let req = RenderRequest::fit(400, 400);
        for turned in [false, true] {
            let (x, y) = (
                lcc_pipeline::render(&a, &ia, &warped_edit(Process::V15, turned), &req),
                lcc_pipeline::render(&b, &ib, &warped_edit(Process::V16, turned), &req),
            );
            assert!(x.image.data == y.image.data, "{what}, turned {turned}: V16 differs from V15");
        }
    }
    for bytes in [pixel_shift(&[]), photo_merge(Half, &[], Orientation::Normal, Some(MergeResult::Hdr))] {
        for p in [Process::V8, Process::V13, Process::V14, Process::V15] {
            let (_, info) = decode(&bytes, 400, p);
            assert!(info.linear_noise.is_none() && info.sensor_noise.is_none(), "{p:?}");
        }
    }
}

/// V16 is V15 and the noise of merges: a source decoded for V16 renders a V15 edit exactly as V15's own decode does, and V16
/// renders it differently; one decoded for V15 does not serve a V16 edit of a merge (it lacks the noise). A raw is decoded for its own process (its look and profile entries depend on it); on a mosaic raw
/// V16 reads the same noise there and gives V15's picture, also where the lens correction and the straightening resample it.
#[test]
fn a_v15_decode_of_a_merge_is_not_reused_for_v16() {
    let source = |bytes: &[u8], p: Process| {
        let (img, info) = decode(bytes, 400, p);
        DecodedSource { options: LoadOptions::of(&edit(p)), ..DecodedSource::new(Arc::new(img), Some(info)) }
    };
    let (v15, v16) = (LoadOptions::of(&edit(Process::V15)), LoadOptions::of(&edit(Process::V16)));
    let req = RenderRequest::fit(400, 400);
    let turn = |d: &DecodedSource, p: Process, turned: bool| {
        lcc_pipeline::render(&d.image, d.info.as_ref().unwrap(), &warped_edit(p, turned), &req).image.data
    };
    let render = |d: &DecodedSource, p: Process| turn(d, p, false);
    for merge in [pixel_shift(&[]), photo_merge(lcc_merge::DngSamples::Half, &[], Orientation::Normal, None)] {
        let (old, new) = (source(&merge, Process::V15), source(&merge, Process::V16));
        assert!(old.serves(&v15) && !old.serves(&v16), "a V15 decode has no noise for V16");
        assert!(new.serves(&v16) && !new.serves(&v15), "a raw's decode is made for its own process");
        assert!(render(&old, Process::V15) == render(&new, Process::V15), "V15 renders the same from either decode");
        for turned in [false, true] {
            assert!(turn(&new, Process::V16, turned) != turn(&new, Process::V15, turned), "V16 uses the merge's noise");
        }
    }
    let mosaic = crate::tests_sensor_noise::noisy_dng(640, 480, 5);
    let (old, new) = (source(&mosaic, Process::V15), source(&mosaic, Process::V16));
    assert!(!old.serves(&v16) && !new.serves(&v15), "a raw's decode is made for its own process");
    assert!(new.info.as_ref().unwrap().linear_noise.is_none());
    for turned in [false, true] {
        assert!(turn(&old, Process::V15, turned) == turn(&new, Process::V16, turned), "a mosaic raw looks the same on V15 and V16, turned {turned}");
    }
    // (the turned edit does go through the resample that V15 changed)
    assert!(turn(&new, Process::V16, true) != turn(&new, Process::V14, true), "V16 has V15's resample");
}

/// Viewing a merge on V16 writes nothing to the catalog: no measurement on the photo, its copy or the log.
#[test]
fn a_merges_noise_is_not_written_to_the_catalog() {
    let dir = crate::tests_xmp::temp_dir("linear-noise-catalog");
    let path = dir.join("merged.dng");
    std::fs::write(&path, pixel_shift(&[])).unwrap();
    let mut s = crate::Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    assert_eq!(s.catalog.photo(id).unwrap().develop.process.process(), Process::LATEST, "a new photo is on the latest process");
    let copy = crate::cmd::organize::virtual_copy(&mut s, id, "Copy 1").unwrap().unwrap();
    let undo = s.undo.len();
    let develop = s.catalog.photo(id).unwrap().develop.clone();
    let done = s.preview_job(id, 400, 300, true, &develop).unwrap().run();
    let decoded = done.loaded.as_ref().expect("the job decodes the file").info.as_ref().unwrap().clone();
    assert!(decoded.linear_noise.is_some(), "the job measured the merge's noise");
    s.accept(&done);
    for who in [id, copy] {
        let p = s.catalog.photo(who).unwrap();
        assert_eq!(p.sensor_noise, None);
        assert_eq!(LoadOptions::for_photo(p).known_noise, None);
    }
    assert_eq!(s.undo.len(), undo);
    assert!(!s.pending_log.iter().any(|op| matches!(op, Op::SetSensorNoise { .. })));
}

/// A smart preview keeps the merge's noise, through its own fit, in a field of its own: what a build from before V16 reads
/// of the stored facts is what it always was.
#[test]
fn a_smart_preview_carries_a_merges_noise() {
    let (img, info) = decode(&pixel_shift(&[]), 600, Process::V16);
    let stored = info.linear_noise.clone().expect("measured");
    let bytes = crate::smart::encode(&img, Some(&info)).unwrap();
    let back = crate::smart::decode(&bytes).unwrap().2.unwrap();
    assert_eq!(back.linear_noise.as_deref(), Some(&*stored));
    assert!(back.sensor_noise.is_none());
    let thumb = crate::smart::encode_as(&img, Some(&info), &crate::smart::THUMB).unwrap();
    let (small, _, back) = crate::smart::decode(&thumb).unwrap();
    let fit = Resample::Resize { from: (img.width, img.height), to: (small.width, small.height), filter: lcc_raster::resample::Filter::Lanczos3 };
    assert_eq!(back.and_then(|i| i.linear_noise).unwrap().steps.last(), Some(&fit));
    let (_, _, back) = crate::smart::decode_fit(&bytes, Some(img.width / 4)).unwrap();
    assert!(back.is_none_or(|i| i.linear_noise.is_none()), "a picture decoded smaller keeps none");
    // V15's proxies have no trace of it
    let (img, info) = decode(&pixel_shift(&[]), 600, Process::V15);
    let old = crate::smart::encode(&img, Some(&info)).unwrap();
    assert!(!old.windows(12).any(|w| w == b"linear_noise"));
    assert!(bytes.windows(12).any(|w| w == b"linear_noise"));
}

/// A Photo Merge of Bayer raws writes the marker that says what it is; one of rendered photos, and a preview (made of small
/// versions of the photos), are marked as not Bayer, so their noise stays measured on the render.
#[test]
fn new_photo_merges_say_what_they_are() {
    use crate::merge::{MergeJob, MergeKind};
    let dir = crate::tests_xmp::temp_dir("linear-noise-marker");
    let bayer: Vec<String> = [0.35f32, 1.0]
        .iter()
        .enumerate()
        .map(|(i, k)| {
            let mut raw = lcc_raw::decode(&crate::tests_sensor_noise::noisy_dng(640, 480, 21 + i as u64)).unwrap();
            if let lcc_raw::RawData::U16(d) = &mut raw.data {
                d.iter_mut().for_each(|v| *v = (256.0 + (f32::from(*v) - 256.0) * k) as u16);
            }
            raw.metadata.exposure_time = Some(f64::from(*k) / 100.0);
            (raw.metadata.f_number, raw.metadata.iso) = (Some(8.0), Some(100));
            let p = dir.join(format!("bracket {i}.dng"));
            std::fs::write(&p, lcc_raw::write_dng(&raw, &lcc_raw::DngWriteOptions { exif: true, ..Default::default() }).unwrap()).unwrap();
            p.to_string_lossy().into_owned()
        })
        .collect();
    let linear: Vec<String> = lcc_merge::synth::bracket_dngs(320, 240, &[-1.0, 1.0])
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let p = dir.join(format!("linear {i}.dng"));
            std::fs::write(&p, b).unwrap();
            p.to_string_lossy().into_owned()
        })
        .collect();
    let job = |kind: MergeKind, paths: &[String], preview: Option<usize>| MergeJob {
        kind,
        finish: Default::default(),
        sources: paths.iter().enumerate().map(|(i, p)| (PhotoId(i as u64 + 1), p.clone())).collect(),
        pixel_shift: None,
        preview,
        work_scale: None,
        album: None,
        read: Arc::new(|p: &str| std::fs::read(p).map_err(|e| e.to_string())),
        frames: None,
        repair: Default::default(),
    };
    let run = |kind, paths: &[String], preview| job(kind, paths, preview).run(&|_, _| true).unwrap().dng;
    let hdr = || MergeKind::Hdr { hdr: lcc_merge::HdrOptions { align: false, ..Default::default() } };
    let marked = |dng: &[u8], what: &str| {
        let xmp = String::from_utf8(lcc_raw::dngupdate::embedded_xmp(dng).unwrap().unwrap()).unwrap();
        assert!(xmp.contains(what), "{what} in {xmp}");
    };
    let merged = run(hdr(), &bayer, None);
    marked(&merged, "lcmg:Result=\"hdr\" lcmg:Sources=\"bayer\" lcmg:Scale=\"1\"");
    assert_eq!(linear_source(&merged), Some(LinearSource::Hdr));
    assert!(decode(&merged, 2000, Process::V16).1.linear_noise.is_some());
    let preview = run(hdr(), &bayer, Some(300));
    marked(&preview, "lcmg:Sources=\"other\"");
    assert_eq!(linear_source(&preview), None);
    let of_linear = run(hdr(), &linear, None);
    marked(&of_linear, "lcmg:Sources=\"other\"");
    assert_eq!(linear_source(&of_linear), None);
    let stack = run(MergeKind::FocusStack { focus: lcc_merge::FocusOptions { align: false } }, &bayer, None);
    marked(&stack, "lcmg:Result=\"focusStack\" lcmg:Sources=\"bayer\"");
    assert_eq!(linear_source(&stack), None);
}

/// A merge's samples are the sensor's, before any white balance: what makes one noise level for all three colours right
/// (`Structure::DemosaicedWarped`). The same photos under daylight's and tungsten's white balance give the same samples and
/// the same level; only the white balance the file states differs.
#[test]
fn a_merge_holds_the_sensors_samples_whatever_the_white_balance() {
    use crate::merge::{MergeJob, MergeKind};
    let dir = crate::tests_xmp::temp_dir("linear-noise-white-balance");
    let merged = |name: &str, neutral: [f64; 3]| {
        let paths: Vec<String> = [0.35f32, 1.0]
            .iter()
            .enumerate()
            .map(|(i, k)| {
                let mut raw = lcc_raw::decode(&crate::tests_sensor_noise::noisy_dng(640, 480, 41 + i as u64)).unwrap();
                if let lcc_raw::RawData::U16(d) = &mut raw.data {
                    d.iter_mut().for_each(|v| *v = (256.0 + (f32::from(*v) - 256.0) * k) as u16);
                }
                raw.color.as_shot_neutral = Some(neutral);
                raw.metadata.exposure_time = Some(f64::from(*k) / 100.0);
                (raw.metadata.f_number, raw.metadata.iso) = (Some(8.0), Some(100));
                let p = dir.join(format!("{name} {i}.dng"));
                std::fs::write(&p, lcc_raw::write_dng(&raw, &lcc_raw::DngWriteOptions { exif: true, ..Default::default() }).unwrap()).unwrap();
                p.to_string_lossy().into_owned()
            })
            .collect();
        let job = MergeJob {
            kind: MergeKind::Hdr { hdr: lcc_merge::HdrOptions { align: false, ..Default::default() } },
            finish: Default::default(),
            sources: paths.iter().enumerate().map(|(i, p)| (PhotoId(i as u64 + 1), p.clone())).collect(),
            pixel_shift: None,
            preview: None,
            work_scale: None,
            album: None,
            read: Arc::new(|p: &str| std::fs::read(p).map_err(|e| e.to_string())),
            frames: None,
            repair: Default::default(),
        };
        job.run(&|_, _| true).unwrap().dng
    };
    let (daylight, tungsten) = (merged("daylight", [0.5, 1.0, 0.7]), merged("tungsten", [0.97, 1.0, 0.35]));
    let (a, b) = (lcc_raw::decode(&daylight).unwrap(), lcc_raw::decode(&tungsten).unwrap());
    let neutral = |raw: &lcc_raw::RawImage| raw.color.as_shot_neutral.unwrap().map(|v| (v * 100.0).round());
    assert_eq!((neutral(&a), neutral(&b)), ([50.0, 100.0, 70.0], [97.0, 100.0, 35.0]), "each file states its own white balance");
    assert!(a.data == b.data, "the samples don't depend on it");
    // (`noisy_dng` divides its sites of red, green and blue by 1, 1.8 and 1.3)
    let view = a.linear_view().unwrap();
    let mean = |c: usize| (0..view.height).flat_map(|y| (0..view.width).map(move |x| (x, y))).map(|(x, y)| f64::from(view.at(x, y)[c])).sum::<f64>();
    let (red, blue) = (mean(0) / mean(1), mean(2) / mean(1));
    assert!((red / 1.8 - 1.0).abs() < 0.02 && (blue / (1.8 / 1.3) - 1.0).abs() < 0.02, "the mosaic's own ratios: {red} {blue}");
    // the level is the sensor's under both (the structure's response depends a little on the multipliers)
    let (day, tung) = (noise_of(&daylight, 2000).unwrap().noise, noise_of(&tungsten, 2000).unwrap().noise);
    for n in [day, tung] {
        assert!(n.a[0] == n.a[1] && n.a[1] == n.a[2]);
    }
    let r = tung.a[1] / day.a[1];
    assert!((0.9..1.1).contains(&r), "{r} times daylight's level");
}
