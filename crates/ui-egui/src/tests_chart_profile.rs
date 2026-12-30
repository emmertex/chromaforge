//! The Create Camera Profile dialog (ported from OneSlips, LR-PROF-CREATE): it opens on a chart photo,

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);

fn opts(h: &Headless) -> crate::chart_profile::ChartProfileDialog {
    match &h.app.ui.dialog {
        Some(Dialog::ChartProfile { opts }) => opts.clone(),
        _ => panic!("the chart dialog is open"),
    }
}

fn write(dir: &std::path::Path, name: &str, light: &str) -> String {
    let corners = lcc_engine::chart_profiling::camprof::ChartCorners::from_rect(90.0, 60.0, 180.0, 120.0);
    let p = dir.join(name);
    std::fs::write(&p, lcc_engine::chart_profiling::demo_chart_dng_of_body(360, 240, &corners, light, true, Some("ABC71")).unwrap()).unwrap();
    p.to_string_lossy().to_string()
}

#[test]
fn the_dialog_reads_the_chart_photo_and_suggests_a_name() {
    // (another test's photo on screen would pause the reading of these)
    lcc_engine::sched::dont_wait_for_other_screens();
    let dir = lcc_testkit::TempDir::new("lcc-ui-chart");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let paths = [write(&dir, "C_D55.dng", "D55"), write(&dir, "C_D55b.dng", "D55")];
    let app = LccApp::new(lcc_engine::Session::new(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    let r = h.app.session.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().filter_map(|v| v.as_u64()).collect();
    h.app.session.execute("library.select", &json!({"ids": [ids[0]], "active": ids[0]})).unwrap();
    crate::menus::run_ui_command(&mut h.app, "dialog.cameraProfile", &json!({})).unwrap().unwrap();
    assert!(h.step_until(T, |h| h.app.chart_profile.shots[0].as_ref().is_some_and(|s| s.prepared.is_some())));
    h.settle(T);
    let o = opts(&h);
    assert!(o.corners[0].is_some(), "the chart was found");
    assert!(o.name.contains("71 · Daylight · Photo"), "{}", o.name);
    assert!(crate::chart_profile::can_build(&h.app, &o));
    assert!(h.app.session.activity.list().is_empty(), "the reading row is gone");
    // turning A01 goes to the other corner this grid can have it in, never a quarter turn out
    for expected in [2, 0] {
        crate::menus::run_ui_command(&mut h.app, "cameraProfile.turn", &json!({})).unwrap().unwrap();
        assert_eq!(opts(&h).turns[0], expected);
    }

    crate::menus::run_ui_command(&mut h.app, "cameraProfile.second", &json!({"id": ids[1]})).unwrap().unwrap();
    assert!(h.step_until(T, |h| h.app.chart_profile.shots[1].as_ref().is_some_and(|s| s.prepared.is_some())));
    h.settle(T);
    let mut o = opts(&h);
    o.lights = ["D55".into(), "D55".into()];
    assert!(crate::chart_profile::start_build(&mut h.app, &o).is_err());

    for (cmd, p) in [("cameraProfile.zoom", json!({"mode": "sideways"})), ("cameraProfile.resolve", json!({"choice": "replace"}))] {
        assert!(crate::menus::run_ui_command(&mut h.app, cmd, &p).unwrap().is_err(), "{cmd} {p}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_report_shows_what_the_build_warns_of() {
    use crate::chart_profile::report_warnings;
    let report = |left_out: [u64; 2], warnings: serde_json::Value| json!({"warnings": warnings, "calibrations": left_out.map(|n| json!({"patchesLeftOut": n}))});
    assert!(report_warnings(&report([0, 0], json!([]))).is_empty());
    let one = lcc_engine::chart_profiling::clipped_warning(1).unwrap();
    assert_eq!(report_warnings(&report([1, 0], json!([one]))), vec![one.clone()], "said once");
    let three = lcc_engine::chart_profiling::clipped_warning(3).unwrap();
    assert_eq!(report_warnings(&report([1, 2], json!(["Another thing", three]))), vec![three.clone(), "Another thing".to_string()]);
    crate::i18n::set_language(crate::i18n::Locale::De);
    let german = report_warnings(&report([3, 0], json!([three])));
    crate::i18n::set_language(crate::i18n::Locale::En);
    assert_eq!(german.len(), 1);
    assert!(german[0].starts_with("3 Farbfelder"), "{german:?}");
}
