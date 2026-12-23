//! The sensor noise of process V14's colour NR (`lcc_pipeline::sensor_noise`) as the engine handles it: the decode
//! measures it on a raw's mosaic only when asked (an edit on V14), describes the development it took, takes the
//! catalog's measurement instead of measuring again, and keeps none for what it can't describe; the session records a
//! measurement once with the photo and its virtual copies (no undo step); a smart preview carries it.

use lcc_catalog::{Op, PhotoId};
use lcc_develop::{DevelopSettings, Process};
use lcc_pipeline::sensor_noise::{Develop, Resample, SourceNoise};
use serde_json::json;

use crate::files::load_bytes_with;
use crate::media::LoadOptions;

/// The sensor noise the synthetic raw is made with (normalised units: black 0, white 1).
const A: f32 = 3e-4;
const B: f32 = 2e-6;

/// A `w × h` RGGB DNG of a smooth scene (a ramp in brightness, a colour cast per site) with Poissonian-Gaussian noise
/// `A · x + B` on every site.
pub(crate) fn noisy_dng(w: usize, h: usize, seed: u64) -> Vec<u8> {
    let (black, white) = (256.0f32, 16000.0f32);
    let mut state = seed | 1;
    let mut uniform = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        ((state >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    };
    let data: Vec<u16> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let site = [1.0f32, 1.8, 1.8, 1.3][(y % 2) * 2 + x % 2];
            let level = (0.04 + 0.3 * x as f32 / w as f32 + 0.05 * y as f32 / h as f32) / site;
            let (u, v) = (uniform(), uniform());
            let normal = (-2.0 * u.ln()).sqrt() * (std::f32::consts::TAU * v).cos();
            let value = level + normal * (A * level + B).sqrt();
            (black + value * (white - black)).round().clamp(0.0, 65535.0) as u16
        })
        .collect();
    crate::tests_xmp::synthetic_dng_of(w, h, "RGGB", data, None, Default::default())
}

fn options(process: Process) -> LoadOptions {
    let mut s = DevelopSettings::for_raw(5000.0, 0.0);
    s.process = process.version();
    LoadOptions::of(&s)
}

fn noise_of(bytes: &[u8], max_edge: usize, o: LoadOptions) -> Option<SourceNoise> {
    load_bytes_with(bytes, max_edge, o).unwrap().1.sensor_noise.map(|n| (*n).clone())
}

/// A V14 decode measures the noise the mosaic has and says how it developed the picture (the demosaic or the binning,
/// the fit), at every level; a V13 decode measures nothing; a decode given the catalog's measurement takes it as it is.
#[test]
fn a_v14_decode_measures_the_sensor_noise_and_a_v13_one_does_not() {
    let bytes = noisy_dng(640, 480, 7);
    let n = noise_of(&bytes, 1000, options(Process::V14)).expect("a V14 decode of a Bayer raw measures its noise");
    assert!((0.75..1.35).contains(&(n.a / A)), "a = {} for {A}", n.a);
    assert!(n.b < 20.0 * B, "b = {} for {B}", n.b);
    assert_eq!(n.develop, Develop::Demosaic(lcc_raw::Method::Ahd));
    assert!(n.steps.is_empty(), "a full-size decode: no fit, no orientation ({:?})", n.steps);
    assert!(n.multipliers.iter().all(|m| m.is_finite() && *m > 0.0));
    // a small level: the bilinear demosaic and a box fit; a thumbnail: binning, then the fit
    let small = noise_of(&bytes, 400, options(Process::V14)).unwrap();
    assert_eq!(small.develop, Develop::Demosaic(lcc_raw::Method::Bilinear));
    assert_eq!(small.steps, vec![Resample::Resize { from: (640, 480), to: (400, 300), filter: lcc_raster::resample::Filter::Box }]);
    let thumb = noise_of(&bytes, 200, options(Process::V14)).unwrap();
    assert_eq!(thumb.develop, Develop::Binned(2));
    assert_eq!(thumb.steps, vec![Resample::Resize { from: (320, 240), to: (200, 150), filter: lcc_raster::resample::Filter::Box }]);
    // the same measurement at every level
    assert_eq!((small.a, small.b, thumb.a, thumb.b), (n.a, n.b, n.a, n.b));
    // V13: none
    assert!(noise_of(&bytes, 1000, options(Process::V13)).is_none());
    // the catalog's measurement, as it is
    let known = LoadOptions { known_noise: Some([1.25e-4f32.to_bits(), 3.5e-6f32.to_bits()]), ..options(Process::V14) };
    let k = noise_of(&bytes, 1000, known).unwrap();
    assert_eq!((k.a, k.b), (1.25e-4, 3.5e-6));
    // each of the models carries to a render
    for m in [&n, &small, &thumb, &k] {
        assert!(m.joint_noise(&[], None).is_some(), "{m:?}");
    }
}

/// What the decode can't describe keeps no sensor noise: a non-Bayer mosaic (X-Trans) and a three-sample (linear) DNG.
/// The noise model names the demosaic the picture was developed with, on either side of the bilinear/AHD boundary (a
/// long edge of 600 is bilinear, 601 is AHD): the model and the demosaic read one choice (`demosaic_method_for`). The
/// picture itself differs between the two (the AHD one has the edge-directed interpolation's detail), so the model is
/// checked against what each decode produced rather than against the constant.
#[test]
fn the_noise_model_names_the_demosaic_either_side_of_the_bilinear_boundary() {
    let bytes = noisy_dng(640, 480, 11);
    for (max_edge, method) in
        [(599, lcc_raw::Method::Bilinear), (600, lcc_raw::Method::Bilinear), (601, lcc_raw::Method::Ahd), (640, lcc_raw::Method::Ahd)]
    {
        let n = noise_of(&bytes, max_edge, options(Process::V14)).unwrap();
        assert_eq!(n.develop, Develop::Demosaic(method), "max_edge {max_edge}");
    }
}

#[test]
fn sources_whose_development_is_not_carried_keep_none() {
    let (w, h) = (360usize, 240usize);
    let data: Vec<u16> = (0..w * h).map(|i| 2000 + (i % 97) as u16).collect();
    let xtrans = crate::tests_xmp::synthetic_dng_cfa(w, h, lcc_raw::Cfa::xtrans(), data, None, Default::default());
    assert!(noise_of(&xtrans, 1000, options(Process::V14)).is_none(), "X-Trans");
    let mut raw = lcc_raw::decode(&noisy_dng(64, 48, 3)).unwrap();
    raw.cpp = 3;
    raw.cfa = None;
    raw.data = lcc_raw::RawData::U16(vec![3000; 64 * 48 * 3]);
    let linear = lcc_raw::write_dng(&raw, &Default::default()).unwrap();
    if let Ok((_, info)) = load_bytes_with(&linear, 1000, options(Process::V14)) {
        assert!(info.sensor_noise.is_none(), "a linear DNG");
    }
}

/// The session records a decode's measurement with the photo and its virtual copies, as bookkeeping (no undo step), once:
/// the next decode takes it from the catalog, and nothing is written again. An edit on V13 has none measured.
#[test]
fn the_session_records_the_measurement_once_for_the_photo_and_its_copies() {
    let dir = std::env::temp_dir().join(format!("lc-sensor-noise-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("noisy.dng");
    std::fs::write(&path, noisy_dng(640, 480, 11)).unwrap();
    let mut s = crate::Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    assert!(s.catalog.photo(id).unwrap().develop.process.process() >= Process::V14, "a new photo is on the latest process");
    let copy = crate::cmd::organize::virtual_copy(&mut s, id, "Copy 1").unwrap().unwrap();
    assert_eq!(s.catalog.photo(copy).unwrap().sensor_noise, None);
    let undo = s.undo.len();
    let job = s.thumb_job(id, 256).unwrap().run();
    s.accept(&job);
    let stored = s.catalog.photo(id).unwrap().sensor_noise.expect("the decode's measurement is kept");
    assert_eq!(stored.version, lcc_pipeline::sensor_noise::MEASUREMENT_VERSION);
    assert!((0.75..1.35).contains(&(stored.a / A)), "a = {}", stored.a);
    assert_eq!(s.catalog.photo(copy).unwrap().sensor_noise, Some(stored), "the virtual copy shares the file's");
    assert_eq!(s.undo.len(), undo, "not an undo step");
    // the next decode takes it from the catalog and writes nothing
    let o = LoadOptions::for_photo(s.catalog.photo(id).unwrap());
    assert_eq!(o.known_noise, Some([stored.a.to_bits(), stored.b.to_bits()]));
    let writes = s.pending_log.iter().filter(|op| matches!(op, Op::SetSensorNoise { .. })).count();
    s.media.clear_sources();
    let again = s.preview_job(id, 400, 300, true, &s.catalog.photo(id).unwrap().develop.clone()).unwrap().run();
    s.accept(&again);
    let after = s.pending_log.iter().filter(|op| matches!(op, Op::SetSensorNoise { .. })).count();
    assert_eq!(after, writes, "measured once");
    // an edit on V13: no measurement asked for
    let mut old = (*s.catalog.photo(id).unwrap().develop).clone();
    old.process = Process::V13.version();
    assert!(!LoadOptions::of(&old).sensor_noise);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A smart preview keeps the sensor noise and the development behind its pixels: decoded at its own size it gives it
/// back, a thumbnail-sized proxy adds its own fit, and a picture decoded smaller in the DCT domain keeps none.
#[test]
fn a_smart_preview_carries_the_sensor_noise() {
    let (img, info) = load_bytes_with(&noisy_dng(640, 480, 13), 600, options(Process::V14)).unwrap();
    let stored = info.sensor_noise.clone().expect("measured");
    let bytes = crate::smart::encode(&img, Some(&info)).unwrap();
    let (_, _, back) = crate::smart::decode(&bytes).unwrap();
    assert_eq!(back.and_then(|i| i.sensor_noise).as_deref(), Some(&*stored));
    let thumb = crate::smart::encode_as(&img, Some(&info), &crate::smart::THUMB).unwrap();
    let (small, _, back) = crate::smart::decode(&thumb).unwrap();
    let carried = back.and_then(|i| i.sensor_noise).expect("a thumbnail proxy keeps it");
    assert_eq!(
        carried.steps.last(),
        Some(&Resample::Resize { from: (img.width, img.height), to: (small.width, small.height), filter: lcc_raster::resample::Filter::Lanczos3 })
    );
    let (shrunk, _, back) = crate::smart::decode_fit(&bytes, Some(img.width / 4)).unwrap();
    assert!(shrunk.width < img.width);
    assert!(back.is_none_or(|i| i.sensor_noise.is_none()), "a picture decoded smaller keeps none");
}

/// The 8-bit export (rendered on the GPU, as the command line's 8-bit render is) of a V14 photo is the CPU's render of
/// the same decode, and the 16-bit export (always the CPU) brought to 8 bits is too: the export's decode (binned and
/// kept at its size) carries the sensor noise to both, and both filter it alike.
#[test]
fn a_v14_export_renders_alike_on_the_gpu_and_the_cpu() {
    if !crate::gpu::available() {
        lcc_testkit::skip!(Gpu, "no GPU adapter");
        return;
    }
    let dir = std::env::temp_dir().join(format!("lc-sensor-noise-export-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("noisy.dng");
    std::fs::write(&path, noisy_dng(1200, 900, 17)).unwrap();
    let mut s = crate::Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    let (space, depth) = (lcc_pipeline::OutputSpace::Srgb, lcc_pipeline::OutputDepth::U8);
    for edge in [400usize, 1200] {
        let job = s.export_job(id, edge, edge, space, depth).unwrap();
        let (settings, request, header) = (job.settings.clone(), job.request, job.info.clone());
        let done = job.run();
        let exported = done.rendered.as_ref().expect("the export renders").image.clone();
        let source = done.loaded.as_ref().expect("the export decodes the file");
        // (the facts the job renders with: the decoder's, with the catalog's on top)
        let info = source.info_or(header);
        let carried = info.sensor_noise.as_deref().expect("the export's decode carries the sensor noise").clone();
        let image = source.image.clone();
        let gpu = crate::media::develop(&image, &info, &settings, &request, None, true).image;
        let cpu = crate::media::develop(&image, &info, &settings, &request, None, false).image;
        let deep = s.render_export(id, edge, edge, space, lcc_pipeline::OutputDepth::U16).unwrap().image;
        let diff = |a: &lcc_raster::Rgba8, b: &lcc_raster::Rgba8| {
            let d: Vec<u8> = a.data.iter().zip(&b.data).flat_map(|(p, q)| (0..3).map(move |c| p[c].abs_diff(q[c]))).collect();
            (d.iter().copied().max().unwrap_or(0), d.iter().map(|v| f64::from(*v)).sum::<f64>() / d.len().max(1) as f64)
        };
        let (a, b, c) = (diff(&exported, &gpu), diff(&gpu, &cpu), diff(&deep, &cpu));
        eprintln!(
            "export {edge}: {:?} decode, steps {:?}; 8-bit export vs GPU {a:?}, GPU vs CPU {b:?}, 16-bit export vs CPU {c:?}",
            carried.develop, carried.steps
        );
        assert_eq!((exported.width, exported.height), (cpu.width, cpu.height));
        assert!(a.0 <= 1 && b.0 <= 1 && b.1 < 0.05, "edge {edge}: export vs GPU {a:?}, GPU vs CPU {b:?}");
        // (8-bit renders are dithered, process V8 on; the 16-bit export's own 8 bits are rounded: within a level, a
        // fifth of one on average)
        assert!(c.0 <= 1 && c.1 < 0.3, "edge {edge}: the 16-bit export at 8 bits vs the CPU render {c:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
