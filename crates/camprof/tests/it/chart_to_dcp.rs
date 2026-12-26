//! A made-up camera photographs a ColorChecker (procedurally: no photograph involved); the chart is
//! found, a profile is built and written as a DCP, and it reads back and reproduces the chart.

use lcc_camprof::{BuildOptions, ChartCorners, RawFrame, Vec3, build, find_chart, orient, refine, synthetic};

fn frame(turns: u8) -> (RawFrame, ChartCorners) {
    let (w, h) = (900usize, 600usize);
    let corners = if turns.is_multiple_of(2) {
        ChartCorners::from_rect(220.0, 150.0, 420.0, 280.0)
    } else {
        ChartCorners::from_rect(300.0, 110.0, 280.0, 420.0)
    };
    let d55 = lcc_camprof::illuminants::white_point_by_name("1931_2", "D55").unwrap();
    let data = synthetic::chart_frame(w, h, &corners, turns, d55, 0.55);
    (RawFrame::from_rgb(w, h, data).unwrap(), corners)
}

fn close(a: &ChartCorners, b: &ChartCorners, tol: f64) -> bool {
    a.points().iter().zip(b.points()).all(|(p, q)| (p[0] - q[0]).abs() < tol && (p[1] - q[1]).abs() < tol)
}

#[test]
fn the_chart_is_found_profiled_and_the_dcp_reads_back() {
    for turns in [0u8, 1, 2, 3] {
        let (frame, truth) = frame(turns);
        let found = find_chart(&frame).expect("the chart is found");
        assert_eq!(found.chart.key, "cc24", "the ColorChecker is not taken for another chart");
        assert_eq!(found.turns, turns);
        assert_eq!(orient(&frame, lcc_camprof::chart(), &truth), turns, "hand-placed corners are oriented by the fit");
        assert!(close(&found.corners, &truth, 12.0), "{:?} vs {truth:?}", found.corners);
        let opts = BuildOptions { camera_model: "the app Test Camera".into(), name: "Chart D55".into(), ..Default::default() };
        let built = build(&frame, &found, &opts).unwrap();
        assert_eq!(built.patches.len(), built.patches_read);
        assert!(built.mean_delta_e < 1.0, "mean ΔE {}", built.mean_delta_e);
        assert!(built.max_delta_e < 3.0, "max ΔE {}", built.max_delta_e);
        // the table does work the matrix alone cannot
        assert!(built.matrix_mean_delta_e > built.mean_delta_e, "{} vs {}", built.matrix_mean_delta_e, built.mean_delta_e);

        let bytes = lcc_raw::dcp::write(&built.dcp).unwrap();
        let back = lcc_raw::dcp::parse(&bytes).unwrap();
        assert_eq!(back.name, "Chart D55");
        assert_eq!(back.model, "the app Test Camera");
        assert_eq!(back.color.illuminant[0], 20, "D55 (EXIF 20)");
        assert!(back.color.forward_matrix[0].is_some());
        let map = back.color.profile.hue_sat_map[0].as_ref().expect("a hue/saturation map");
        assert_eq!((map.hue_divisions, map.sat_divisions, map.val_divisions), (90, 30, 1));
    }
}

#[test]
fn corners_placed_by_hand_are_moved_onto_the_chart() {
    let (frame, truth) = frame(0);
    let p = truth.points();
    let nudged = ChartCorners {
        top_left: [p[0][0] + 9.0, p[0][1] - 7.0],
        top_right: [p[1][0] - 6.0, p[1][1] + 5.0],
        bottom_right: [p[2][0] + 8.0, p[2][1] + 6.0],
        bottom_left: [p[3][0] - 5.0, p[3][1] - 8.0],
    };
    let refined = refine(&frame, lcc_camprof::chart(), &nudged, 0).expect("close enough to refine");
    // (a sampling square is 60 % of a cell and a patch 84 %: anywhere within ~8 px samples only the patch)
    assert!(close(&refined.corners, &truth, 10.0), "{:?} vs {truth:?}", refined.corners);
    let opts = BuildOptions { camera_model: "the app Test Camera".into(), ..Default::default() };
    let built = build(&frame, &refined, &opts).unwrap();
    assert!(built.mean_delta_e < 1.0, "mean ΔE {}", built.mean_delta_e);
    assert_eq!(built.dcp.name, "the app Test Camera · Daylight · Photo", "the default name is the camera, the light and the mode");
}

#[test]
fn bad_input_is_an_error_not_a_panic() {
    let (frame, truth) = frame(0);
    let located = lcc_camprof::Located { corners: truth, turns: 0, score: None, chart: lcc_camprof::chart() };
    let mut opts = BuildOptions { camera_model: "X".into(), illuminant: "Moonlight".into(), ..Default::default() };
    assert!(build(&frame, &located, &opts).is_err());
    opts.illuminant = "D65".into();
    opts.camera_model = " ".into();
    assert!(build(&frame, &located, &opts).is_err());
    opts.camera_model = "X".into();
    // a grid off the picture, a collapsed one, NaN corners
    for corners in [
        ChartCorners::from_rect(5000.0, 5000.0, 100.0, 80.0),
        ChartCorners::from_rect(10.0, 10.0, 0.0, 0.0),
        ChartCorners::from_rect(f64::NAN, 3.0, 100.0, 80.0),
    ] {
        let l = lcc_camprof::Located { corners, turns: 7, score: None, chart: lcc_camprof::chart() };
        assert!(build(&frame, &l, &opts).is_err(), "{corners:?}");
        let _ = refine(&frame, lcc_camprof::chart(), &corners, 3);
    }
    // a frame with no chart: nothing is found
    let blank = RawFrame::from_rgb(300, 200, vec![[0.2, 0.2, 0.2]; 60_000]).unwrap();
    assert!(find_chart(&blank).is_none());
    // one pixel frames
    let tiny = RawFrame::from_rgb(1, 1, vec![[0.5; 3]]).unwrap();
    assert!(find_chart(&tiny).is_none());
    let _ = Vec3::ONE;
}

fn frame_under(light: &str) -> (RawFrame, ChartCorners) {
    let (w, h) = (900usize, 600usize);
    let corners = ChartCorners::from_rect(220.0, 150.0, 420.0, 280.0);
    let white = lcc_camprof::illuminants::white_point_by_name("1931_2", light).unwrap();
    let data = synthetic::chart_frame(w, h, &corners, 0, white, 0.55);
    (RawFrame::from_rgb(w, h, data).unwrap(), corners)
}

#[test]
fn two_lights_make_a_dual_illuminant_profile() {
    use lcc_camprof::{Located, Shot, build_dual};
    let (day, dc) = frame_under("D65");
    let (tung, tc) = frame_under("A");
    let opts = BuildOptions { camera_model: "the app Test Camera".into(), ..Default::default() };
    // given daylight first: calibration 1 is still the lower colour temperature (DNG order)
    let dual = build_dual(
        &Shot { frame: &day, located: Located { corners: dc, turns: 0, score: None, chart: lcc_camprof::chart() }, illuminant: "D65" },
        &Shot { frame: &tung, located: Located { corners: tc, turns: 0, score: None, chart: lcc_camprof::chart() }, illuminant: "A" },
        &opts,
    )
    .unwrap();
    assert_eq!(dual.dcp.name, "the app Test Camera · Tungsten + D65 · Photo");
    assert_eq!(dual.calibrations[0].illuminant, "A");
    assert!(dual.calibrations.iter().all(|c| c.mean_delta_e < 1.0), "{} / {}", dual.calibrations[0].mean_delta_e, dual.calibrations[1].mean_delta_e);
    let back = lcc_raw::dcp::parse(&lcc_raw::dcp::write(&dual.dcp).unwrap()).unwrap();
    assert_eq!(back.color.illuminant, [17, 21], "StdA, then D65");
    let (cm1, cm2) = (back.color.color_matrix[0].unwrap(), back.color.color_matrix[1].unwrap());
    let (fm1, fm2) = (back.color.forward_matrix[0].unwrap(), back.color.forward_matrix[1].unwrap());
    let differ = |a: &lcc_raw::Mat3, b: &lcc_raw::Mat3| a.0.iter().flatten().zip(b.0.iter().flatten()).any(|(x, y)| (x - y).abs() > 1e-3);
    assert!(differ(&cm1, &cm2) && differ(&fm1, &fm2), "each light has its own calibration");
    let (m1, m2) = (back.color.profile.hue_sat_map[0].as_ref().unwrap(), back.color.profile.hue_sat_map[1].as_ref().unwrap());
    assert_eq!(
        (m1.hue_divisions, m1.sat_divisions, m1.val_divisions, m1.srgb_value),
        (m2.hue_divisions, m2.sat_divisions, m2.val_divisions, m2.srgb_value)
    );
    assert_ne!(m1.data, m2.data);
}

#[test]
fn the_same_light_twice_is_refused() {
    use lcc_camprof::{Located, Shot, build_dual};
    let (a, ac) = frame_under("D65");
    let (b, bc) = frame_under("D65");
    let opts = BuildOptions { camera_model: "X".into(), ..Default::default() };
    let shot = |f, c, l| Shot { frame: f, located: Located { corners: c, turns: 0, score: None, chart: lcc_camprof::chart() }, illuminant: l };
    // declared alike
    let e = build_dual(&shot(&a, ac, "D65"), &shot(&b, bc, "D75"), &opts).unwrap_err();
    assert!(e.to_string().contains("same light"), "{e}");
    // declared apart, but the camera saw one light
    let e = build_dual(&shot(&a, ac, "D65"), &shot(&b, bc, "A"), &opts).unwrap_err();
    assert!(e.to_string().contains("same light"), "{e}");
    assert_eq!(lcc_camprof::nearest_illuminant(2900.0), "A");
    assert_eq!(lcc_camprof::nearest_illuminant(5600.0), "D55");
    assert_eq!(lcc_camprof::nearest_illuminant(f64::NAN), "D55");
}

#[test]
fn which_photo_each_calibration_came_from_is_told() {
    use lcc_camprof::{Located, Shot, build_dual};
    let (day, dc) = frame_under("D65");
    let (tung, tc) = frame_under("A");
    let opts = BuildOptions { camera_model: "X".into(), ..Default::default() };
    let day = Shot { frame: &day, located: Located { corners: dc, turns: 0, score: None, chart: lcc_camprof::chart() }, illuminant: "D65" };
    let tung = Shot { frame: &tung, located: Located { corners: tc, turns: 0, score: None, chart: lcc_camprof::chart() }, illuminant: "StdA" };
    // the lower colour temperature is the first calibration, whichever way they were given
    assert_eq!(build_dual(&day, &tung, &opts).unwrap().source, [1, 0]);
    assert_eq!(build_dual(&tung, &day, &opts).unwrap().source, [0, 1]);
}

#[test]
fn lights_less_than_25_mired_apart_are_refused_and_others_accepted() {
    use lcc_camprof::{Located, Shot, build_dual};
    let (tung, tc) = frame_under("A");
    let (day, dc) = frame_under("D65");
    let opts = BuildOptions { camera_model: "X".into(), ..Default::default() };
    let shot = |f, c, l| Shot { frame: f, located: Located { corners: c, turns: 0, score: None, chart: lcc_camprof::chart() }, illuminant: l };
    // the camera sees two lights, but D65 and D75 are 21 mired apart as named
    let e = build_dual(&shot(&tung, tc, "D65"), &shot(&day, dc, "D75"), &opts).unwrap_err();
    assert!(e.to_string().contains("mired apart"), "{e}");
    // D55 and D65 are 28 apart
    build_dual(&shot(&tung, tc, "D55"), &shot(&day, dc, "D65"), &opts).expect("far enough apart");
}

#[test]
fn a_light_has_one_name_and_one_temperature() {
    let (frame, truth) = frame(0);
    let located = lcc_camprof::Located { corners: truth, turns: 0, score: None, chart: lcc_camprof::chart() };
    for (given, is) in [("a", "A"), ("StdA", "A"), (" d55 ", "D55"), ("D-65", "D65")] {
        let opts = BuildOptions { camera_model: "X".into(), illuminant: given.into(), ..Default::default() };
        assert_eq!(build(&frame, &located, &opts).unwrap().illuminant, is, "{given}");
        assert_eq!(lcc_camprof::illuminant_cct(given), lcc_camprof::illuminant_cct(is), "{given}");
    }
    for name in lcc_camprof::ILLUMINANTS {
        // the fit orders the lights by these; the renderer weighs them by the DCP's codes
        let code = u16::from(lcc_camprof::illuminants::ExifLightSource::from_name(name).unwrap().tag());
        assert_eq!(lcc_camprof::illuminant_cct(name), lcc_raw::color::illuminant_temperature(code), "{name}");
    }
    for other in ["b", "Daylight", "shade", "6500K", ""] {
        assert_eq!(lcc_camprof::illuminant_cct(other), None, "{other}");
    }
}

#[test]
fn uneven_light_is_evened_out_on_a_chart_lying_any_way_round() {
    for turns in [0u8, 1, 2, 3] {
        let (plain, corners) = frame(turns);
        // the greys lie in one row of the chart: across the frame, or down it when the chart is on its side
        let ramp = |i: usize| {
            let along = if turns % 2 == 0 { (i % plain.width) as f32 / plain.width as f32 } else { (i / plain.width) as f32 / plain.height as f32 };
            1.0 - 0.3 * along
        };
        let data: Vec<[f32; 3]> = plain.pixels().iter().enumerate().map(|(i, p)| p.map(|v| v * ramp(i))).collect();
        let lit = RawFrame::from_rgb(plain.width, plain.height, data).unwrap();
        let located = lcc_camprof::Located { corners, turns, score: None, chart: lcc_camprof::chart() };
        let opts = BuildOptions { camera_model: "X".into(), ..Default::default() };
        let built = build(&lit, &located, &opts).unwrap();
        assert!(built.notes.iter().any(|n| n.ends_with("correction kept")), "turns {turns}: {:?}", built.notes);
        assert!(built.mean_delta_e < 1.0, "turns {turns}: mean ΔE {}", built.mean_delta_e);
    }
}

#[test]
fn a_grid_that_cannot_be_the_chart_is_refused_not_profiled() {
    let (frame, truth) = frame(0);
    let chart = lcc_camprof::chart();
    let opts = BuildOptions { camera_model: "X".into(), ..Default::default() };
    let error = |corners: ChartCorners, turns: u8| {
        let located = lcc_camprof::Located { corners, turns, score: None, chart };
        build(&frame, &located, &opts).map(|b| b.mean_delta_e).unwrap_err().to_string()
    };
    // a quarter turn would lay 4 columns over a grid that is 6 wide
    for turns in [1, 3] {
        assert!(error(truth, turns).contains("quarter turn"), "{}", error(truth, turns));
    }
    // mirrored: the corners go round the other way
    let [tl, tr, br, bl] = truth.points();
    let mirrored = ChartCorners { top_left: tr, top_right: tl, bottom_right: bl, bottom_left: br };
    assert!(error(mirrored, 0).contains("usable grid"), "{}", error(mirrored, 0));
    // partly off the picture, on every side (left and above as much as right and below)
    for (dx, dy) in [(-300.0, 0.0), (0.0, -220.0), (360.0, 0.0), (0.0, 240.0)] {
        let [top_left, top_right, bottom_right, bottom_left] = truth.points().map(|p| [p[0] + dx, p[1] + dy]);
        let moved = ChartCorners { top_left, top_right, bottom_right, bottom_left };
        assert!(error(moved, 0).contains("outside the picture"), "{dx} {dy}: {}", error(moved, 0));
    }
}

#[test]
fn a_spydercheckr_24_is_found_as_itself_and_profiled() {
    let chart = &lcc_camprof::reference::SPYDERCHECKR_24;
    let (w, h) = (900usize, 600usize);
    let d55 = lcc_camprof::illuminants::white_point_by_name("1931_2", "D55").unwrap();
    // upright (4 columns, 6 rows) and on its side, as it lies in a landscape photo
    let (tall, wide) = (ChartCorners::from_rect(330.0, 90.0, 260.0, 390.0), ChartCorners::from_rect(220.0, 150.0, 420.0, 280.0));
    for (turns, truth) in [(0u8, tall), (1, wide), (2, tall), (3, wide)] {
        let data = synthetic::chart_frame_of(chart, w, h, &truth, turns, d55, 0.55);
        let frame = RawFrame::from_rgb(w, h, data).unwrap();
        let found = find_chart(&frame).expect("the SpyderCHECKR is found");
        assert_eq!(found.chart.key, "spyder24");
        assert_eq!(found.turns, turns);
        assert!(close(&found.corners, &truth, 12.0), "{:?} vs {truth:?}", found.corners);
        assert_eq!(orient(&frame, chart, &truth), turns, "hand-placed corners are oriented by the fit");
        let opts = BuildOptions { camera_model: "the app Test Camera".into(), ..Default::default() };
        let built = build(&frame, &found, &opts).unwrap();
        assert!(built.mean_delta_e < 1.0, "mean ΔE {}", built.mean_delta_e);
        assert!(built.patches.iter().all(|p| p.id.ends_with(['E', 'F', 'G', 'H'])), "the SpyderCHECKR's own patch ids");
    }
}

/// The chart of [`frame`] with the white patch's pixels replaced: every `one_in`th by `value`, the others left alone.
fn with_white(value: f32, one_in: usize) -> (RawFrame, lcc_camprof::Located) {
    let (plain, corners) = frame(0);
    let chart = lcc_camprof::chart();
    let white = chart.patches.iter().enumerate().max_by(|a, b| a.1.lab[0].total_cmp(&b.1.lab[0])).unwrap().0;
    let (centre, half) = (corners.patch_centre(chart.layout, white), corners.patch_extent(chart.layout, 0.84));
    let mut data = plain.pixels().to_vec();
    let mut n = 0usize;
    for y in (centre[1] - half[1]).ceil() as usize..(centre[1] + half[1]) as usize {
        for x in (centre[0] - half[0]).ceil() as usize..(centre[0] + half[0]) as usize {
            n += 1;
            if n.is_multiple_of(one_in) {
                data[y * plain.width + x] = [value; 3];
            }
        }
    }
    let located = lcc_camprof::Located { corners, turns: 0, score: None, chart };
    (RawFrame::from_rgb(plain.width, plain.height, data).unwrap(), located)
}

fn built_from((frame, located): &(RawFrame, lcc_camprof::Located)) -> lcc_camprof::Built {
    build(frame, located, &BuildOptions { camera_model: "the app Test Camera".into(), ..Default::default() }).unwrap()
}

#[test]
fn a_blown_white_patch_is_left_out_of_the_profile() {
    let blown = built_from(&with_white(1.08, 1));
    assert_eq!((blown.patches_read, blown.patches_used, blown.patches_clipped), (24, 23, 1));
    let out: Vec<&str> = blown.patches.iter().filter(|p| p.left_out).map(|p| p.name.as_str()).collect();
    assert_eq!(out.len(), 1, "{out:?}");
    // whatever the blown patch reads, the profile and its figures are the same
    let other = built_from(&with_white(3.0, 1));
    assert_eq!(blown.dcp.color.forward_matrix, other.dcp.color.forward_matrix);
    assert_eq!(blown.dcp.color.color_matrix, other.dcp.color.color_matrix);
    assert_eq!(blown.neutral, other.neutral);
    assert_eq!((blown.mean_delta_e, blown.max_delta_e), (other.mean_delta_e, other.max_delta_e));
    assert!(blown.mean_delta_e < 1.0, "mean ΔE {}", blown.mean_delta_e);

    let clean = built_from(&frame_located());
    assert_eq!((clean.patches_used, clean.patches_clipped), (24, 0));
    assert!(clean.patches.iter().all(|p| !p.left_out));
}

fn frame_located() -> (RawFrame, lcc_camprof::Located) {
    let (frame, corners) = frame(0);
    (frame, lcc_camprof::Located { corners, turns: 0, score: None, chart: lcc_camprof::chart() })
}

#[test]
fn a_patch_with_a_few_blown_pixels_counts_as_blown_from_two_percent() {
    // the average stays far below the clip level in both
    assert_eq!(built_from(&with_white(1.08, 20)).patches_clipped, 1, "5 % of the pixels");
    assert_eq!(built_from(&with_white(1.08, 200)).patches_clipped, 0, "0.5 % of the pixels");
}

/// What the app shows of the written profile: the DCP read back and rendered by the renderer's own colour model and
/// hue/saturation map, at the as-shot white a click on a grey patch gives, its exposure matched on the greys. Returns
/// the mean and largest CIEDE2000 against the chart.
fn rendered_by_the_app(frame: &RawFrame, located: &lcc_camprof::Located, built: &lcc_camprof::Built) -> (f64, f64) {
    use lcc_camprof::color::{ciede2000, lab_to_xyz};
    use lcc_color::{D50, D65, REC2020, bradford};
    let back = lcc_raw::dcp::parse(&lcc_raw::dcp::write(&built.dcp).unwrap()).unwrap();
    let measured = lcc_camprof::reference::measure_rotated(frame, located.chart, &located.corners, lcc_camprof::SAMPLE_FRACTION, located.turns);
    let greys: Vec<usize> = built.neutral_ids.iter().map(|id| measured.ids.iter().position(|i| i == id).unwrap()).collect();
    let mut neutral = [0.0f64; 3];
    for &i in &greys {
        let c = measured.camera_rgb[i].v;
        for (n, v) in neutral.iter_mut().zip(c) {
            *n += v / c[1] / greys.len() as f64;
        }
    }
    let mut color = back.color.clone();
    color.as_shot_neutral = Some(neutral);
    let white = lcc_raw::color::neutral_to_xy(&color, neutral);
    let matrix = lcc_raw::color::camera_to_xyz_d50(&color, white);
    let tables = lcc_raw::profile::ProfileTables::new(&color.profile, lcc_raw::color::illuminant_weight(&color, white)).expect("a map");
    let into = REC2020.from_xyz().mul(&bradford(D50, D65));
    let out = bradford(D65, D50).mul(&REC2020.to_xyz());
    let rendered: Vec<[f64; 3]> = measured
        .camera_rgb
        .iter()
        .map(|c| {
            let working = into.apply(matrix.apply(c.v)).map(|v| v as f32);
            out.apply(tables.apply(working, 1.0).map(f64::from))
        })
        .collect();
    let reference: Vec<Vec3> = (0..measured.ids.len()).map(|i| measured.reference_lab(i)).collect();
    let d50 = lcc_camprof::target::dng_d50();
    let gain = (greys.iter().map(|&i| (lab_to_xyz(reference[i], d50).v[1] / rendered[i][1]).ln()).sum::<f64>() / greys.len() as f64).exp();
    let errors: Vec<f64> =
        rendered.iter().zip(&reference).map(|(xyz, lab)| ciede2000(lab_to_xyz(*lab, d50), Vec3::from_array(xyz.map(|v| v * gain)), d50)).collect();
    (errors.iter().sum::<f64>() / errors.len() as f64, errors.iter().copied().fold(0.0, f64::max))
}

#[test]
fn the_written_dcp_renders_the_chart_as_well_as_the_report_says() {
    let (frame, _) = frame(0);
    let found = find_chart(&frame).expect("the chart is found");
    let opts = BuildOptions { camera_model: "the app Test Camera".into(), ..Default::default() };
    let built = build(&frame, &found, &opts).unwrap();
    let (mean, max) = rendered_by_the_app(&frame, &found, &built);
    assert!((mean - built.mean_delta_e).abs() < 0.3, "app {mean}, report {}", built.mean_delta_e);
    assert!(max < built.max_delta_e + 1.0, "app {max}, report {}", built.max_delta_e);
}
