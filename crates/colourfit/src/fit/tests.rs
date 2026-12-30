use super::*;
use crate::dataset::{Sample, White};
use std::path::PathBuf;

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn truth() -> (Model, Vec<[f32; 2]>) {
    let cm1 = Mat3([[0.9, -0.3, -0.05], [-0.5, 1.4, 0.1], [-0.1, 0.3, 0.6]]);
    let cm2 = Mat3([[0.8, -0.25, -0.05], [-0.45, 1.3, 0.15], [-0.08, 0.22, 0.7]]);
    let mut fm = vec![0.70, 0.18, 0.08, 0.28, 0.80, -0.08, 0.02, -0.15, 0.95, 0.66, 0.22, 0.08, 0.26, 0.83, -0.09, 0.03, -0.12, 0.92];
    project_fm(&mut fm);
    let fm = fm_of(&fm);
    let mut t = table::identity();
    for h in 0..table::HUES {
        for s in 0..table::SATS {
            let a = (h as f32 * 4.0).to_radians();
            let sat = s as f32 / (table::SATS - 1) as f32;
            t.data[h * table::SATS + s] = [5.0 * a.sin() * sat.min(0.3) / 0.3, 1.0 + 0.08 * a.cos() * sat, 1.0];
        }
    }
    let tone: Vec<[f32; 2]> = std::iter::once([0.0, 0.0])
        .chain((0..32).map(|i| {
            let x = 2f32.powf(-12.0 + 12.0 * i as f32 / 31.0);
            let y = (x.powf(0.5) / (x.powf(0.5) + 0.3) * 1.3).min(0.999);
            [x, y]
        }))
        .collect();
    (Model { cm: [cm1, cm2], fm: Some(fm), hsm: Some([t.clone(), t]), raw_baseline: 0.0, dng_baseline: None }, tone)
}

fn synthetic(model: &Model, lut: &pipe::Lut) -> Vec<PhotoSamples> {
    let mut rng = Lcg(7);
    let temps = [2800.0, 3200.0, 3600.0, 4200.0, 4800.0, 5200.0, 5600.0, 6000.0, 6500.0, 7000.0, 7500.0, 3000.0, 5400.0, 6200.0];
    temps
        .iter()
        .enumerate()
        .map(|(i, &t)| {
            let xy = lcc_color::cct::temp_tint_to_xy(t, 0.0);
            let g = g_of_temp(t);
            let cm = Mat3(std::array::from_fn(|r| std::array::from_fn(|c| g * model.cm[0].0[r][c] + (1.0 - g) * model.cm[1].0[r][c])));
            let n = cm.apply(xy.to_xyz());
            let n = n.map(|v| v / n[1]);
            // Lightroom renders every photo with the camera's baseline (a raw's own, a DNG's from its file)
            let dec = model.photo(&LookModel::default(), &FileColour::default(), n);
            let samples = (0..300)
                .map(|_| {
                    let k = 0.02 + 0.6 * rng.next().powi(2);
                    let r: [f64; 3] = std::array::from_fn(|_| 0.1 + 0.9 * rng.next());
                    let camera: [f32; 3] = std::array::from_fn(|c| (n[c] * r[c] * k) as f32);
                    let xyz = lut.eval(dec.scene(camera));
                    Sample { camera, lightroom_xyz: xyz.map(|v| v as f32), weight: 1.0, pos: [0.5, 0.5] }
                })
                .collect();
            PhotoSamples {
                photo: i,
                look: "Adobe Standard".into(),
                make: "TESTCAM".into(),
                model: "Synthetic 1".into(),
                white: White { neutral: n, lightroom_temp_tint: Some((t, 0.0)), baseline_exposure: 0.0, analog_balance: None },
                samples,
                held_out: i % 5 == 0,
                raw_path: PathBuf::new(),
                export_path: PathBuf::new(),
                dng: None,
                probe: false,
                lens: None,
            }
        })
        .collect()
}

#[test]
fn fit_recovers_a_known_profile() {
    let (model, tone) = truth();
    let lut = lut_for(&tone).unwrap();
    let photos = synthetic(&model, &lut);
    let cal = fit(&photos, &FitOptions { contributor: Some("Test".into()), rounds: 3, ..Default::default() }).unwrap();
    cal.validate().unwrap();
    let e = &cal.evidence.looks[0];
    eprintln!("held-out ΔE00 before {:?} after {:?}; white points {}", e.before, e.after, cal.evidence.white_points);
    assert!(e.after.median < 1.5, "{e:?}");
    assert!(e.after.median < e.before.median);
    let json = cal.to_json().unwrap();
    assert!(!json.contains("TESTCAM/") && !json.contains("raw_path"));
}

/// Issue #1485: Lightroom renders a raw without colour tags (a CR2) as bright as the converted DNG of the same camera,
/// whose `BaselineExposure` carries the converter's per-model baseline. Fitted on both kinds, the calibration carries
/// that baseline for the raws; fitted on raws alone it can't tell it from the tone curve, carries none, and has
/// converted DNGs drop their own instead (the tone holds it already).
#[test]
fn fit_finds_the_raw_baseline_from_dngs_and_raws() {
    let (model, tone) = truth();
    let lut = lut_for(&tone).unwrap();
    const BASELINE: f64 = 0.35;
    let lr = Model { raw_baseline: BASELINE, ..model.clone() };
    let mut photos = synthetic(&lr, &lut);
    for (i, p) in photos.iter_mut().enumerate() {
        if i % 2 == 0 {
            // a converted DNG: its own matrices and the baseline in the file
            p.white.baseline_exposure = BASELINE;
            p.dng = Some(DngMatrices {
                illuminant: [17, 21],
                color_matrix: model.cm.map(Some),
                forward_matrix: model.fm.map_or([None, None], |f| f.map(Some)),
            });
        }
    }
    let cal = fit(&photos, &FitOptions { contributor: Some("Test".into()), rounds: 2, ..Default::default() }).unwrap();
    cal.validate().unwrap();
    let b = cal.camera.raw_baseline_exposure.expect("a raw baseline from a mixed set");
    assert!((b - BASELINE).abs() <= 0.05, "fitted {b}, want {BASELINE}");
    assert_eq!(cal.camera.dng_baseline_exposure, None, "a mixed set's DNGs keep their own baseline");
    let e = &cal.evidence.looks[0];
    assert!(e.after.median < 1.5, "{e:?}");
    // raws only: no baseline
    let raws: Vec<PhotoSamples> = synthetic(&lr, &lut);
    let cal = fit(&raws, &FitOptions { contributor: Some("Test".into()), rounds: 1, ..Default::default() }).unwrap();
    assert_eq!(cal.camera.raw_baseline_exposure, None);
    assert_eq!(cal.camera.dng_baseline_exposure, Some(0.0), "DNGs drop the baseline the tone holds already");
    cal.validate().unwrap();
}

#[test]
fn fit_hostile_inputs_are_errors() {
    assert!(fit(&[], &FitOptions::default()).is_err());
    let (model, tone) = truth();
    let lut = lut_for(&tone).unwrap();
    let mut photos = synthetic(&model, &lut);
    photos.truncate(3);
    for p in &mut photos {
        p.white.neutral = [f64::NAN, 0.0, -1.0];
        p.white.lightroom_temp_tint = Some((f64::INFINITY, f64::NAN));
        for s in &mut p.samples {
            s.camera = [f32::NAN, 1e30, -5.0];
        }
    }
    assert!(fit(&photos, &FitOptions::default()).is_err());
    let mut mixed = synthetic(&model, &lut);
    mixed[1].model = "Other".into();
    assert!(fit(&mixed, &FitOptions::default()).is_err());
}

/// The synthetic photos of `model`, rendered through another (brighter, flatter) tone curve and named `look`.
fn other_look(model: &Model, look: &str) -> Vec<PhotoSamples> {
    let tone: Vec<[f32; 2]> = std::iter::once([0.0, 0.0])
        .chain((0..32).map(|i| {
            let x = 2f32.powf(-12.0 + 12.0 * i as f32 / 31.0);
            [x, (x.powf(0.42) / (x.powf(0.42) + 0.22) * 1.2).min(0.999)]
        }))
        .collect();
    let lut = lut_for(&tone).unwrap();
    let mut photos = synthetic(model, &lut);
    for p in &mut photos {
        p.look = look.into();
    }
    photos
}

#[test]
fn fit_on_base_adds_a_look_and_keeps_the_camera_model_and_existing_looks() {
    let (model, tone) = truth();
    let base = fit(&synthetic(&model, &lut_for(&tone).unwrap()), &FitOptions { rounds: 2, ..Default::default() }).unwrap();
    let cal = fit_on_base(&other_look(&model, "Adobe Color"), &base, false, &FitOptions { rounds: 2, ..Default::default() }).unwrap();
    cal.validate().unwrap();
    assert_eq!(cal.camera, base.camera, "the camera model is the base file's, untouched");
    assert_eq!(cal.looks.first(), base.looks.first(), "the base's looks stay as they were, and its default stays first");
    assert_eq!(cal.looks.len(), base.looks.len() + 1);
    let added = cal.looks.last().unwrap();
    assert_eq!(added.name, "Adobe Color", "the look keeps Lightroom's profile name, which photos are matched by");
    let ev = cal.evidence.looks.iter().find(|e| e.name == "Adobe Color").unwrap();
    assert!(ev.photos > 0 && ev.held_out > 0, "{ev:?}");
    assert!(ev.after.median < ev.before.median, "{ev:?}");
    assert_eq!(cal.evidence.photos, base.evidence.photos, "the camera model's evidence is the base's");
    assert!(cal.evidence.looks.iter().any(|e| e.name == "Adobe Standard"));
}

#[test]
fn fit_on_base_refuses_a_look_it_has_unless_replacing_and_another_camera() {
    let (model, tone) = truth();
    let lut = lut_for(&tone).unwrap();
    let base = fit(&synthetic(&model, &lut), &FitOptions { rounds: 1, ..Default::default() }).unwrap();
    let again = other_look(&model, "Adobe Standard");
    let err = fit_on_base(&again, &base, false, &FitOptions::default()).unwrap_err();
    assert!(err.0.contains("--replace-looks"), "{err}");
    let replaced = fit_on_base(&again, &base, true, &FitOptions { rounds: 1, ..Default::default() }).unwrap();
    assert_eq!(replaced.camera, base.camera);
    assert_eq!(replaced.looks.len(), base.looks.len(), "the look is refitted in its place");
    assert_ne!(replaced.looks[0].tone_curve, base.looks[0].tone_curve);
    let mut foreign = other_look(&model, "Adobe Color");
    for p in &mut foreign {
        p.model = "Other 2".into();
    }
    assert!(fit_on_base(&foreign, &base, false, &FitOptions::default()).is_err());
    assert!(fit_on_base(&[], &base, false, &FitOptions::default()).is_err());
}

#[test]
fn fit_on_base_with_a_process_adds_an_entry_and_keeps_the_look_for_older_processes() {
    let (model, tone) = truth();
    let base = fit(&synthetic(&model, &lut_for(&tone).unwrap()), &FitOptions { rounds: 1, ..Default::default() }).unwrap();
    let opts = FitOptions { rounds: 1, since_process: Some(8), ..Default::default() };
    let cal = fit_on_base(&other_look(&model, "Adobe Standard"), &base, false, &opts).unwrap();
    assert_eq!(cal.camera, base.camera);
    assert_eq!(cal.looks.len(), base.looks.len() + 1);
    let id = lcc_camdb::calibration::look_id("Adobe Standard");
    assert_eq!(cal.look(&id), base.look(&id), "older processes keep the base file's look");
    assert_eq!(cal.look_at(&id, 8).and_then(|l| l.since_process), Some(8));
    assert!(cal.evidence.looks.iter().any(|e| e.since_process == Some(8) && e.held_out > 0));
    let again = fit_on_base(&other_look(&model, "Adobe Standard"), &cal, false, &opts).unwrap_err();
    assert!(again.0.contains("--replace-looks"), "{again}");
}

/// Issue #1119: the gate keeps a fit that beats the current colour for every file, one that loses to it (on raws,
/// the per-photo JPEG fit) but beats the plain colour for files with matrices of their own only, and refuses the rest.
#[test]
fn gate_verdict_scopes_a_fit_that_loses_to_the_per_photo_fit() {
    let d = |median: f32, p95: f32| DeltaE { median, p95 };
    // the issue's numbers: fitted 1.84 / 6.11 against the CR2s' JPEG fit 1.63 / 4.31; far better than plain colour
    assert_eq!(gate_verdict(Some((d(1.63, 4.31), d(1.84, 6.11))), (d(4.0, 10.0), d(1.9, 6.0))), Verdict::OwnMatrixOnly);
    assert_eq!(gate_verdict(Some((d(3.0, 8.0), d(1.5, 4.0))), (d(4.0, 10.0), d(1.9, 6.0))), Verdict::Beats);
    assert_eq!(gate_verdict(Some((d(1.63, 4.31), d(1.84, 6.11))), (d(1.5, 4.0), d(1.9, 6.0))), Verdict::Fails);
    // both the median and p95 must improve
    assert_eq!(gate_verdict(Some((d(2.0, 4.0), d(1.0, 5.0))), (d(2.0, 4.0), d(1.0, 5.0))), Verdict::Fails);
    // hostile numbers never pass
    assert_eq!(gate_verdict(Some((d(f32::NAN, 4.0), d(1.0, 1.0))), (d(f32::NAN, f32::NAN), d(1.0, 1.0))), Verdict::Fails);
}

/// Makes and models are matched without case, as `dataset::collect` matches them: probes written with
/// `--make testcam` fit beside the real raws of TESTCAM.
#[test]
fn fit_takes_one_camera_whatever_the_case_of_its_name() {
    let (model, tone) = truth();
    let mut photos = synthetic(&model, &lut_for(&tone).unwrap());
    photos[0].make = "testcam".into();
    photos[1].model = "SYNTHETIC 1".into();
    fit(&photos, &FitOptions { rounds: 1, ..Default::default() }).unwrap();
}

/// The base look ships with the camera model, so it must be checked on photos it was not fitted on: another look's
/// held-out photos don't stand in for it.
#[test]
fn fit_refuses_a_base_look_with_no_held_out_photo() {
    let (model, tone) = truth();
    let mut photos = synthetic(&model, &lut_for(&tone).unwrap());
    for p in &mut photos {
        p.held_out = false;
    }
    photos.extend(other_look(&model, "Adobe Color"));
    let err = fit(&photos, &FitOptions { rounds: 1, ..Default::default() }).unwrap_err();
    assert!(err.0.contains("Adobe Standard") && err.0.contains("held-out"), "{err}");
}

#[test]
fn fit_refuses_more_looks_than_a_calibration_holds_before_fitting() {
    let (model, tone) = truth();
    let photos = synthetic(&model, &lut_for(&tone).unwrap());
    let max = lcc_camdb::calibration::MAX_LOOKS;
    let many: Vec<PhotoSamples> = (0..=max).map(|i| PhotoSamples { look: format!("Look {i}"), ..photos[0].clone() }).collect();
    let err = fit(&many, &FitOptions::default()).unwrap_err();
    assert!(err.0.contains(&format!("{max} looks")), "{err}");
}

/// Checks on `fit --base` that don't need the fit come first: the photos here could not be fitted at all.
#[test]
fn fit_on_base_refuses_what_it_cannot_file_before_fitting() {
    let (model, tone) = truth();
    let photos = synthetic(&model, &lut_for(&tone).unwrap());
    let base = fit(&photos, &FitOptions { rounds: 1, ..Default::default() }).unwrap();
    let unfittable: Vec<PhotoSamples> = photos.iter().map(|p| PhotoSamples { look: "Other".into(), samples: Vec::new(), ..p.clone() }).collect();
    let err = fit_on_base(&unfittable, &base, false, &FitOptions { since_process: Some(1), ..Default::default() }).unwrap_err();
    assert!(err.0.contains("--since-process"), "{err}");
    let mut swapped = base.clone();
    swapped.camera.illuminants = [21, 17];
    let err = fit_on_base(&unfittable, &swapped, false, &FitOptions::default()).unwrap_err();
    assert!(err.0.contains("illuminant"), "{err}");
    let max = lcc_camdb::calibration::MAX_LOOKS;
    let many: Vec<PhotoSamples> = (0..max).map(|i| PhotoSamples { look: format!("Look {i}"), ..unfittable[0].clone() }).collect();
    let err = fit_on_base(&many, &base, false, &FitOptions::default()).unwrap_err();
    assert!(err.0.contains(&format!("{max} looks")), "{err}");
}

/// A converted DNG under a model fitted on raws alone renders at the model's DNG baseline, not the file's
/// (`Dcp::apply`), so the analytic decode the fit works with must too.
#[test]
fn the_analytic_decode_takes_the_baseline_the_profile_gives_a_dng() {
    let (model, tone) = truth();
    let photos = synthetic(&model, &lut_for(&tone).unwrap());
    let mut dng = photos[0].clone();
    dng.white.baseline_exposure = 0.5;
    dng.dng = Some(DngMatrices { illuminant: [17, 21], color_matrix: model.cm.map(Some), forward_matrix: [None, None] });
    let gain = |m: &Model| decodes(m, &LookModel::default(), &[&dng])[0].as_ref().unwrap().gain();
    assert!((gain(&model) - 2f32.powf(0.5)).abs() < 1e-5, "the file's own without one in the model");
    let raws_only = Model { dng_baseline: Some(0.0), ..model.clone() };
    assert!((gain(&raws_only) - 1.0).abs() < 1e-5, "{}", gain(&raws_only));
}

/// `AnalogBalance` scales the camera's values before the neutral is read as a white, and a profile keeps the file's.
#[test]
fn analog_balance_is_part_of_the_white() {
    let (model, tone) = truth();
    let photos = synthetic(&model, &lut_for(&tone).unwrap());
    let balanced: Vec<PhotoSamples> = photos
        .iter()
        .cloned()
        .map(|mut p| {
            p.white.analog_balance = Some([2.0, 1.0, 1.25]);
            p.white.neutral = [p.white.neutral[0] * 2.0, p.white.neutral[1], p.white.neutral[2] * 1.25];
            p
        })
        .collect();
    let white = |p: &PhotoSamples| decodes(&model, &LookModel::default(), &[p])[0].as_ref().unwrap().white;
    let (a, b) = (white(&photos[3]), white(&balanced[3]));
    assert!((a.x - b.x).abs() < 1e-6 && (a.y - b.y).abs() < 1e-6, "{a:?} vs {b:?}");
    let fit = |set: &[PhotoSamples]| fit_white(&set.iter().collect::<Vec<_>>(), &model.cm).0;
    for (x, y) in fit(&photos).iter().zip(&fit(&balanced)) {
        for (x, y) in x.0.iter().flatten().zip(y.0.iter().flatten()) {
            assert!((x - y).abs() < 1e-9, "{x} vs {y}");
        }
    }
}

/// The decode the fit models is the app's: hue/saturation map, exposure gain, look table, in that order.
#[test]
fn the_analytic_decode_orders_the_profile_tables_as_the_app_does() {
    let (model, tone) = truth();
    let photos = synthetic(&model, &lut_for(&tone).unwrap());
    let mut table = table::identity();
    for (i, e) in table.data.iter_mut().enumerate() {
        *e = [8.0 * (i as f32 * 0.07).sin(), 1.0 + 0.2 * (i as f32 * 0.03).cos(), 0.9];
    }
    let look = LookModel { offset: 0.4, table: Some(table) };
    let d = decodes(&model, &look, &[&photos[2]])[0].clone().unwrap();
    let color = model.color_data(&look, &FileColour::default(), photos[2].white.neutral);
    let g = lcc_raw::color::illuminant_weight(&color, d.white);
    let tables = lcc_raw::profile::ProfileTables::new(&color.profile, g).unwrap();
    for camera in [[0.3, 0.4, 0.2], [0.05, 0.2, 0.4], [0.6, 0.3, 0.1]] {
        let st = d.stages(camera);
        // (the decode's input to the tables, taken back from the map's input)
        let (_, _, _, from) = tables.parts();
        let rec: [f32; 3] = std::array::from_fn(|i| from[i][0] * st.hsm_in[0] + from[i][1] * st.hsm_in[1] + from[i][2] * st.hsm_in[2]);
        let want = tables.apply(rec, d.gain());
        for c in 0..3 {
            assert!((st.scene[c] - f64::from(want[c])).abs() < 1e-4, "{camera:?}: {:?} vs {want:?}", st.scene);
        }
    }
}

/// The profile the analytic model decodes with is the one the written calibration applies.
#[test]
fn the_models_profile_is_the_calibrations() {
    let (model, tone) = truth();
    let model = Model { raw_baseline: 0.3, dng_baseline: Some(0.0), ..model };
    let look = LookModel { offset: 0.2, table: Some(table::identity()) };
    let fitted = FittedLook { name: "Adobe Standard".into(), look: look.clone(), lut: lut_for(&tone).unwrap(), tone };
    let who = Who { make: "TESTCAM", model: "Synthetic 1", contributor: None, editor: Editor::Lightroom };
    let cal = assemble(&who, &model, &[fitted], model.fm.unwrap(), Evidence::default());
    let mut written = cal.look_dcp(&cal.looks[0]).color;
    written.profile.tone_curve = None;
    let got = model.profile(&look).color;
    assert_eq!(got.illuminant, written.illuminant);
    assert_eq!((got.color_matrix, got.forward_matrix), (written.color_matrix, written.forward_matrix));
    assert_eq!(got.profile, written.profile);
    assert_eq!(
        (got.baseline_exposure, got.raw_baseline_exposure, got.dng_baseline_exposure),
        (written.baseline_exposure, written.raw_baseline_exposure, written.dng_baseline_exposure)
    );
}

/// `photo` as a converted DNG of the same camera: colour matrices of its own.
fn converted(photo: &PhotoSamples, model: &Model) -> PhotoSamples {
    let dng = DngMatrices { illuminant: [17, 21], color_matrix: model.cm.map(Some), forward_matrix: [None, None] };
    PhotoSamples { dng: Some(dng), ..photo.clone() }
}

/// Too few DNGs among the raws to estimate the raws' baseline: the tone then holds the camera's, so the DNGs' own must
/// not be added on top.
#[test]
fn fit_keeps_a_dngs_own_baseline_out_when_the_tone_is_the_raws() {
    let (model, tone) = truth();
    let mut photos = synthetic(&model, &lut_for(&tone).unwrap());
    photos[1] = converted(&photos[1], &model);
    let cal = fit(&photos, &FitOptions { rounds: 1, ..Default::default() }).unwrap();
    assert_eq!((cal.camera.raw_baseline_exposure, cal.camera.dng_baseline_exposure), (None, Some(0.0)));
}

/// A probe DNG added to a set of raws has colour matrices but is no converted photo.
#[test]
fn fit_does_not_count_a_probe_as_a_converted_dng() {
    let (model, tone) = truth();
    let mut photos = synthetic(&model, &lut_for(&tone).unwrap());
    let probes: Vec<PhotoSamples> =
        photos.iter().take(4).map(|p| PhotoSamples { probe: true, photo: p.photo + 100, ..converted(p, &model) }).collect();
    photos.extend(probes);
    let cal = fit(&photos, &FitOptions { rounds: 1, ..Default::default() }).unwrap();
    assert_eq!(cal.camera.dng_baseline_exposure, Some(0.0));
}

/// `--lens` is a selection, not a label: the other lenses' photos are left out.
#[test]
fn fit_for_a_lens_takes_that_lens_only() {
    let (model, tone) = truth();
    let mut photos = synthetic(&model, &lut_for(&tone).unwrap());
    for p in &mut photos {
        p.lens = Some("Wide 24mm".into());
    }
    let others: Vec<PhotoSamples> =
        photos.iter().take(6).map(|p| PhotoSamples { lens: Some("Tele 85mm".into()), photo: p.photo + 100, ..p.clone() }).collect();
    let n = photos.iter().filter(|p| !p.held_out).count();
    photos.extend(others);
    photos.push(PhotoSamples { lens: None, photo: 200, ..photos[0].clone() });
    let opts = |lens: &str| FitOptions { rounds: 1, lens: Some(lens.into()), ..Default::default() };
    let cal = fit(&photos, &opts("wide  24MM")).unwrap();
    assert_eq!(cal.lens.as_deref(), Some("wide  24MM"));
    assert_eq!(cal.evidence.photos as usize, n);
    let err = fit(&photos, &opts("Macro 100mm")).unwrap_err();
    assert!(err.0.contains("Macro 100mm") && err.0.contains("Tele 85mm"), "{err}");
}

#[test]
fn fit_on_base_keeps_the_base_files_lens() {
    let (model, tone) = truth();
    let lensed = |mut set: Vec<PhotoSamples>, lens: &str| {
        for p in &mut set {
            p.lens = Some(lens.into());
        }
        set
    };
    let lut = lut_for(&tone).unwrap();
    let one = FitOptions { rounds: 1, ..Default::default() };
    let base = fit(&lensed(synthetic(&model, &lut), "Wide 24mm"), &FitOptions { lens: Some("Wide 24mm".into()), ..one.clone() }).unwrap();
    let more = lensed(other_look(&model, "Adobe Color"), "Wide 24mm");
    let cal = fit_on_base(&more, &base, false, &one).unwrap();
    assert_eq!(cal.lens.as_deref(), Some("Wide 24mm"));
    let tele = lensed(other_look(&model, "Adobe Color"), "Tele 85mm");
    assert!(fit_on_base(&tele, &base, false, &one).is_err(), "photos of another lens than the file's");
    let err = fit_on_base(&more, &base, false, &FitOptions { lens: Some("Tele 85mm".into()), ..one }).unwrap_err();
    assert!(err.0.contains("Wide 24mm"), "{err}");
}

/// A `dcp:` choice applies only to a camera its model names, and `fit --base` takes photos by the calibration's
/// aliases: the candidate must render on each raw under the raw's own model.
#[test]
fn the_candidate_renders_whatever_model_the_base_file_calls_the_camera() {
    let dir = lcc_testkit::TempDir::new("colourfit-candidate");
    let path = dir.path().join("a.dng");
    std::fs::write(&path, crate::testraw::dng([0.3, 0.3, 0.7, 0.7], Vec::new())).unwrap();
    let (model, tone) = truth();
    let mut photo = synthetic(&model, &lut_for(&tone).unwrap()).swap_remove(0);
    photo.raw_path = path;
    let pairs = [Pair { photo: 0, camera: [0.0; 3], xyz: [0.0; 3], lab: [0.0; 3], w: 1.0, pos: [0.5, 0.5] }];
    let read = |name: &str, offset: f64| {
        let dcp = lcc_raw::dcp::Dcp { model: name.into(), ..model.profile(&LookModel { offset, table: None }) };
        real_outputs(&[&photo], &pairs, Some(dcp)).unwrap()[0].unwrap()
    };
    let named = read(crate::testraw::MODEL, -2.0);
    let other = read("Another Name", -2.0);
    let flat = read(crate::testraw::MODEL, 0.0);
    assert!(named[1] < flat[1] * 0.9, "the offset shows: {named:?} vs {flat:?}");
    assert!((named[1] - other[1]).abs() < 1e-6, "{named:?} vs {other:?}");
}

#[test]
fn matrices_that_explode_or_collapse_are_refused() {
    let diag = |a: f64| Mat3([[a, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    assert!(matrix_ok(&diag(7.99)) && matrix_ok(&diag(-7.99)));
    assert!(!matrix_ok(&diag(8.0)) && !matrix_ok(&diag(-8.0)));
    assert!(matrix_ok(&diag(2e-5)));
    assert!(!matrix_ok(&diag(1e-5)) && !matrix_ok(&diag(0.0)));
    assert!(!matrix_ok(&diag(f64::NAN)) && !matrix_ok(&diag(f64::INFINITY)));
}

#[test]
fn a_closed_loop_round_that_does_not_improve_is_undone() {
    let (mut model, tone) = truth();
    let mut looks = vec![FittedLook { name: "a".into(), look: LookModel::default(), lut: lut_for(&tone).unwrap(), tone }];
    let mut best = None;
    assert!(keep_if_better(&mut best, 2.0, &mut model, &mut looks));
    for worse in [3.0, 2.0, f64::NAN] {
        model.raw_baseline = 1.0;
        looks[0].look.offset = 1.0;
        assert!(!keep_if_better(&mut best, worse, &mut model, &mut looks), "{worse}");
        assert_eq!((model.raw_baseline, looks[0].look.offset), (0.0, 0.0), "{worse}");
    }
    model.raw_baseline = 0.5;
    assert!(keep_if_better(&mut best, 1.0, &mut model, &mut looks));
    assert_eq!(model.raw_baseline, 0.5);
}

#[test]
fn the_raw_baseline_needs_three_photos_of_each_kind() {
    let (model, tone) = truth();
    let photos = synthetic(&model, &lut_for(&tone).unwrap());
    let estimate = |dngs: usize, raws: usize| {
        let set: Vec<PhotoSamples> = photos
            .iter()
            .take(dngs + raws)
            .enumerate()
            .map(|(i, p)| PhotoSamples { photo: i, ..if i < dngs { converted(p, &model) } else { p.clone() } })
            .collect();
        let refs: Vec<&PhotoSamples> = set.iter().collect();
        fit_raw_baseline(&model, &refs, &pairs(&refs, LM_SAMPLES)).unwrap()
    };
    assert!(estimate(3, 3).is_some());
    assert_eq!(estimate(2, 8), None);
    assert_eq!(estimate(8, 2), None);
}

/// The synthetic photos have no raw to render, so the fit is never compared with the app's colour and must not claim
/// to beat it.
#[test]
fn a_fit_that_was_never_compared_with_the_apps_colour_is_kept_for_dngs_only() {
    let d = |median: f32, p95: f32| DeltaE { median, p95 };
    assert_eq!(gate_verdict(None, (d(4.0, 10.0), d(1.9, 6.0))), Verdict::OwnMatrixOnly);
    assert_eq!(gate_verdict(None, (d(1.0, 1.0), d(1.9, 6.0))), Verdict::Fails);
    let (model, tone) = truth();
    let cal = fit(&synthetic(&model, &lut_for(&tone).unwrap()), &FitOptions { rounds: 1, ..Default::default() }).unwrap();
    assert!(cal.own_matrix_only);
}

/// A second look whose photos don't spread over brightness is left out; it doesn't stop the fit of the others.
#[test]
fn a_look_without_a_brightness_range_is_left_out() {
    let (model, tone) = truth();
    let mut photos = synthetic(&model, &lut_for(&tone).unwrap());
    let flat = other_look(&model, "Adobe Color").into_iter().map(|mut p| {
        let one = p.samples[0];
        p.samples.iter_mut().for_each(|s| *s = one);
        p.white.neutral = photos[0].white.neutral;
        p.white.lightroom_temp_tint = photos[0].white.lightroom_temp_tint;
        p.samples = vec![photos[0].samples[0]; p.samples.len()];
        p.photo += 100;
        p
    });
    let flat: Vec<PhotoSamples> = flat.collect();
    let base = fit(&photos, &FitOptions { rounds: 1, ..Default::default() }).unwrap();
    let err = fit_on_base(&flat, &base, false, &FitOptions { rounds: 1, ..Default::default() }).unwrap_err();
    assert!(err.0.contains("no look"), "{err}");
    photos.extend(flat);
    let cal = fit(&photos, &FitOptions { rounds: 1, ..Default::default() }).unwrap();
    assert_eq!(cal.looks.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["Adobe Standard"]);
}

#[test]
fn a_prior_with_one_forward_matrix_uses_it_for_both_as_with_one_colour_matrix() {
    let (model, _) = truth();
    let fm = model.fm.unwrap();
    let (_, got) = ordered_tags([17, 21], &[Some(model.cm[0]), None], &[None, Some(fm[1])]).unwrap();
    assert_eq!(got, Some([fm[1], fm[1]]));
}

#[test]
fn the_fits_illuminant_blend_is_the_apps() {
    let color = lcc_raw::ColorData { illuminant: ILLUMINANTS, ..Default::default() };
    for t in [2000.0, 2856.0, 3500.0, 4500.0, 5500.0, 6504.0, 9000.0] {
        let app = lcc_raw::color::illuminant_weight(&color, lcc_color::cct::temp_tint_to_xy(t, 0.0));
        assert!((g_of_temp(t) - app).abs() < 0.01, "{t}: {} vs {app}", g_of_temp(t));
    }
}
