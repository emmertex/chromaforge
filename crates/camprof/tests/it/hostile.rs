//! Hostile chart photos and corners: each case gives an error, `None` or a finite, writable profile, never a panic.

use lcc_camprof::{BuildOptions, ChartCorners, Located, RawFrame, Shot, build, build_dual, find_chart, orient, refine};

fn frame(w: usize, h: usize, px: [f32; 3]) -> RawFrame {
    RawFrame::from_rgb(w, h, vec![px; w * h]).unwrap()
}

fn corners(v: [f64; 8]) -> ChartCorners {
    ChartCorners { top_left: [v[0], v[1]], top_right: [v[2], v[3]], bottom_right: [v[4], v[5]], bottom_left: [v[6], v[7]] }
}

/// A profile that came back `Ok` must be usable: every number finite and the matrices in the
/// range the DCP reader accepts.
fn assert_sane(built: &lcc_camprof::Built, what: &str) {
    for (name, v) in [("mean", built.mean_delta_e), ("max", built.max_delta_e), ("matrix mean", built.matrix_mean_delta_e)] {
        assert!(v.is_finite(), "{what}: {name} dE {v}");
    }
    assert!(built.neutral.iter().all(|v| v.is_finite()), "{what}: neutral {:?}", built.neutral);
    let sane = |m: &Option<lcc_raw::Mat3>| m.as_ref().is_none_or(|m| m.0.iter().flatten().all(|v| v.is_finite() && v.abs() < 64.0));
    assert!(built.dcp.color.color_matrix.iter().all(sane), "{what}: colour matrix");
    assert!(built.dcp.color.forward_matrix.iter().all(sane), "{what}: forward matrix");
    // and it must survive being written
    assert!(lcc_raw::dcp::write(&built.dcp).is_ok(), "{what}: the DCP does not write");
}

fn assert_located_sane(l: &Located, what: &str) {
    assert!(l.corners.points().iter().flatten().all(|v| v.is_finite()), "{what}: corners {:?}", l.corners);
    assert!(l.corners.is_usable(), "{what}: unusable corners {:?}", l.corners);
    assert!(l.turns < 4, "{what}: turns {}", l.turns);
}

/// Frames with no chart in them that no amount of corner placing can profile.
const NO_CHART: [(&str, usize, usize, [f32; 3]); 4] = [
    ("one pixel", 1, 1, [0.5; 3]),
    ("all black", 64, 48, [0.0; 3]),
    ("NaN pixels", 64, 48, [f32::NAN; 3]),
    ("infinite and huge pixels", 64, 48, [f32::INFINITY, -1.0, 1e30]),
];

#[test]
fn hostile_frames_never_find_a_chart_or_build_a_profile() {
    let bad_corners = [
        [0.0; 8],
        [f64::NAN; 8],
        [f64::INFINITY, 0.0, -1e300, 5.0, 1e300, 1e300, 0.0, 1.0],
        [0.0, 0.0, 10.0, 0.0, 10.0, 10.0, 0.0, 10.0],
        [-50.0, -50.0, 1e6, -50.0, 1e6, 1e6, -50.0, 1e6],
        [10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0, 10.0],
    ];
    for (what, w, h, px) in NO_CHART {
        let f = frame(w, h, px);
        assert!(find_chart(&f).is_none(), "{what}: a chart found in nothing");
        for c in bad_corners {
            let c = corners(c);
            if let Some(l) = refine(&f, lcc_camprof::chart(), &c, 9) {
                assert_located_sane(&l, what);
            }
            assert!(orient(&f, lcc_camprof::chart(), &c) < 4, "{what}: orient out of range");
            for turns in [0, 3, 200] {
                let located = Located { corners: c, turns, score: None, chart: lcc_camprof::chart() };
                let opts = BuildOptions { camera_model: "Test".into(), ..Default::default() };
                assert!(build(&f, &located, &opts).is_err(), "{what}: built a profile from {c:?} turns {turns}");
                let shot = Shot { frame: &f, located, illuminant: "D55" };
                let other = Shot { frame: &f, located, illuminant: "A" };
                assert!(build_dual(&shot, &other, &opts).is_err(), "{what}: built a dual profile from {c:?} turns {turns}");
            }
        }
    }
}

#[test]
fn a_flat_colour_frame_with_sane_corners_is_an_error_or_a_sane_profile() {
    // 300x200 of one colour: there is a grid to sample but no chart in it. Whatever comes back,
    // an Ok result must be finite and writable, and a found chart must have usable corners.
    let f = frame(300, 200, [0.2, 0.4, 0.1]);
    if let Some(l) = find_chart(&f) {
        assert_located_sane(&l, "find_chart on flat colour");
    }
    let c = corners([20.0, 20.0, 280.0, 20.0, 280.0, 180.0, 20.0, 180.0]);
    if let Some(l) = refine(&f, lcc_camprof::chart(), &c, 0) {
        assert_located_sane(&l, "refine on flat colour");
    }
    for turns in 0..4 {
        let located = Located { corners: c, turns, score: None, chart: lcc_camprof::chart() };
        let opts = BuildOptions { camera_model: "Test".into(), ..Default::default() };
        match build(&f, &located, &opts) {
            Ok(built) => assert_sane(&built, "flat colour"),
            Err(e) => assert!(!e.to_string().is_empty(), "an error that says nothing"),
        }
    }
}

#[test]
fn bad_options_are_errors() {
    let f = frame(64, 48, [0.3; 3]);
    let located = Located { corners: corners([4.0, 4.0, 60.0, 4.0, 60.0, 44.0, 4.0, 44.0]), turns: 0, score: None, chart: lcc_camprof::chart() };
    for (model, light) in [("", "D55"), ("X", "nonsense"), ("X", ""), ("\u{0}", "D65")] {
        let opts = BuildOptions { camera_model: model.into(), illuminant: light.into(), ..Default::default() };
        assert!(build(&f, &located, &opts).is_err(), "{model:?} {light:?}");
    }
    // the camera's name is refused for itself, whatever the picture
    for model in ["\u{0}", "Cam\u{0}era", "Cam\nera"] {
        let opts = BuildOptions { camera_model: model.into(), illuminant: "D65".into(), ..Default::default() };
        let e = build(&f, &located, &opts).unwrap_err().to_string();
        assert!(e.contains("camera's name"), "{model:?}: {e}");
    }
    let opts = BuildOptions { camera_model: "X".into(), ..Default::default() };
    let a = Shot { frame: &f, located, illuminant: "D55" };
    let same = Shot { frame: &f, located, illuminant: "D55" };
    assert!(build_dual(&a, &same, &opts).is_err());
    let unknown = Shot { frame: &f, located, illuminant: "Moonlight" };
    assert!(build_dual(&a, &unknown, &opts).is_err());
}
