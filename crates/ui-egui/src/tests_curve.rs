use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::panels::edit::StackedCurve;
use crate::{LccApp, Services};
use lcc_develop::Process;
use lcc_pipeline::ParametricCurve;

const T: Duration = Duration::from_secs(20);

fn curve_open(channel: &str) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 2000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.right = crate::state::RightPanel::Edit;

    h.app.ui.solo_section("curve");
    h.app.ui.curve_channel = channel.into();
    h.step();
    h.step();
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn develop(h: &Headless) -> lcc_develop::DevelopSettings {
    let id = h.app.session.active().expect("active photo");
    (*h.app.session.develop_of(id).unwrap_or_default()).clone()
}

fn pts(v: &[lcc_geom::Point]) -> Vec<(f64, f64)> {
    v.iter().map(|p| (p.x, p.y)).collect()
}

fn curve_side(h: &mut Headless) -> f64 {
    let r = h.request("ui.widgets", json!({"filter": "curve"}), T);
    let w = r["result"].as_array().unwrap().iter().find(|w| w["id"] == "curve").cloned().unwrap_or_else(|| panic!("curve widget on screen: {r}"));
    w["rect"][2].as_f64().unwrap()
}

#[test]
fn point_curve_points_drag_clamp_add_type_and_delete() {
    let mut h = curve_open("master");

    {
        exec(&mut h, "develop.curve", json!({"channel": "master", "points": [[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]]}));
        h.step();
        let side = curve_side(&mut h);
        let undo_before = h.app.session.undo.len();

        let r = h.request("ui.dragWidget", json!({"id": "curve", "fx": 0.5, "fy": 0.5, "dx": -0.1 * side, "dy": -0.2 * side, "steps": 12}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let c = pts(&develop(&h).curve.master);
        assert_eq!(c.len(), 3, "dragging moves the point, it doesn't add one: {c:?}");
        assert!((c[1].0 - 0.4).abs() < 0.03, "x follows the pointer: {c:?}");
        assert!((c[1].1 - 0.7).abs() < 0.03, "y follows the pointer: {c:?}");
        assert_eq!(h.app.session.undo.len(), undo_before + 1, "one undo step per drag");
    }

    {
        exec(&mut h, "develop.curve", json!({"channel": "master", "points": [[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]]}));
        h.step();
        let side = curve_side(&mut h);

        let r = h.request(
            "ui.dragWidget",
            json!({"id": "curve", "fx": 0.5, "fy": 0.5, "dx": -0.1 * side, "dy": -0.2 * side, "steps": 12, "alt": true}),
            T,
        );
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let c = pts(&develop(&h).curve.master);
        assert_eq!(c.len(), 3, "{c:?}");
        assert!(c[1].0 < 0.5 && c[1].0 > 0.485, "x moves a tenth of the pointer: {c:?}");
        assert!(c[1].1 > 0.51 && c[1].1 < 0.525, "y moves a tenth of the pointer: {c:?}");
    }

    {
        exec(&mut h, "develop.curve", json!({"channel": "master", "points": [[0.0, 0.0], [0.3, 0.3], [0.6, 0.6], [1.0, 1.0]]}));
        h.step();
        let side = curve_side(&mut h);

        let r = h.request("ui.dragWidget", json!({"id": "curve", "fx": 0.3, "fy": 0.7, "dx": 0.5 * side, "dy": 0.0, "steps": 12}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let c = pts(&develop(&h).curve.master);
        assert_eq!(c.len(), 4, "{c:?}");
        assert!(c[1].0 < c[2].0 && c[1].0 > 0.55, "clamped just left of its neighbour: {c:?}");
        assert_eq!(c[2], (0.6, 0.6), "the neighbour stays: {c:?}");
    }

    {
        let close = [[0.0, 0.0], [0.5, 0.5], [0.508, 0.6], [0.515, 0.3], [1.0, 1.0]];
        exec(&mut h, "develop.curve", json!({"channel": "master", "points": close}));
        h.step();
        let side = curve_side(&mut h);
        let r = h.request("ui.dragWidget", json!({"id": "curve", "fx": 0.508, "fy": 0.4, "dx": 0.05 * side, "dy": -0.1 * side, "steps": 8}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let c = pts(&develop(&h).curve.master);
        assert_eq!(c.len(), 5, "{c:?}");
        assert!(c.windows(2).all(|w| w[0].0 <= w[1].0), "the points stay in order: {c:?}");
        assert!(c[2].0 > 0.5 && c[2].0 < 0.515, "the dragged point stays between its neighbours: {c:?}");
    }

    {
        exec(&mut h, "develop.curve", json!({"channel": "master", "points": [[0.0, 0.0], [1.0, 1.0]]}));
        h.step();

        let r = h.request("ui.clickWidget", json!({"id": "curve", "fx": 0.3, "fy": 0.72}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let c = pts(&develop(&h).curve.master);
        assert_eq!(c.len(), 3, "{c:?}");
        assert!((c[1].0 - 0.3).abs() < 0.01, "x follows the click: {c:?}");
        assert!((c[1].1 - c[1].0).abs() < 1e-9, "the new point sits on the line: {c:?}");

        exec(&mut h, "develop.curve", json!({"channel": "master", "points": S_CURVE}));
        h.step();
        let before = lcc_color::spline::MonotoneCurve::new(&S_CURVE.map(|[x, y]| (x, y)));
        let r = h.request("ui.clickWidget", json!({"id": "curve", "fx": 0.5, "fy": 0.4}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let c = pts(&develop(&h).curve.master);
        assert_eq!(c.len(), 5, "{c:?}");
        assert!((c[2].1 - before.eval(c[2].0)).abs() < 1e-9, "the new point sits on the curve: {c:?}");
    }

    {
        exec(&mut h, "develop.curve", json!({"channel": "master", "points": [[0.0, 0.0], [1.0, 1.0]]}));
        h.step();
        let r = h.request("ui.clickWidget", json!({"id": "curve", "fx": 0.5, "fy": 0.5}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        type_into(&mut h, "curvePointOutput", "160");
        let c = pts(&develop(&h).curve.master);
        assert_eq!(c.len(), 3, "{c:?}");
        assert!((c[1].1 - 160.0 / 255.0).abs() < 1e-9, "output typed: {c:?}");
        type_into(&mut h, "curvePointInput", "100");
        let c = pts(&develop(&h).curve.master);
        assert!((c[1].0 - 100.0 / 255.0).abs() < 1e-9, "input typed: {c:?}");

        type_into(&mut h, "curvePointInput", "400");
        let c = pts(&develop(&h).curve.master);
        assert!(c[1].0 < c[2].0, "kept before its neighbour: {c:?}");
        type_into(&mut h, "curvePointOutput", "abc");
        assert_eq!(pts(&develop(&h).curve.master), c);
    }

    {
        exec(&mut h, "develop.curve", json!({"channel": "master", "points": [[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]]}));
        h.step();

        let r = h.request("ui.clickWidget", json!({"id": "curve", "fx": 0.0, "fy": 1.0, "button": "right"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        assert!(h.app.widgets.iter().all(|(id, _)| id != "curveMenu:deletePoint"), "end points cannot be deleted");
        assert!(h.app.widgets.iter().any(|(id, _)| id == "curveMenu:resetAll"), "the menu itself is open");
        let r = h.request("ui.key", json!({"key": "Escape"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let r = h.request("ui.clickWidget", json!({"id": "curve", "fx": 0.5, "fy": 0.5, "button": "right"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        let r = h.request("ui.clickWidget", json!({"id": "curveMenu:deletePoint"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        assert_eq!(pts(&develop(&h).curve.master), vec![(0.0, 0.0), (1.0, 1.0)]);
    }
}

fn click_widget(h: &mut Headless, id: &str, count: u64) {
    let r = h.request("ui.clickWidget", json!({"id": id, "count": count}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
}

const S_CURVE: [[f64; 2]; 4] = [[0.0, 0.0], [0.25, 0.15], [0.75, 0.85], [1.0, 1.0]];

#[test]
fn channel_double_click_resets_one_curve_and_reset_resets_all() {
    let mut h = curve_open("master");

    {
        exec(&mut h, "develop.curve", json!({"channel": "master", "points": S_CURVE}));
        exec(&mut h, "develop.curve", json!({"channel": "green", "points": S_CURVE}));
        h.step();
        click_widget(&mut h, "curveChannel:green", 2);
        let c = develop(&h).curve;
        assert!(c.green.is_empty(), "green resets: {:?}", c.green);
        assert_eq!(c.master.len(), 4, "the other channels stay");
        assert_eq!(h.app.ui.curve_channel, "green");
    }

    {
        for ch in ["master", "red", "blue"] {
            exec(&mut h, "develop.curve", json!({"channel": ch, "points": S_CURVE}));
        }
        exec(&mut h, "develop.set", json!({"control": "curve.highlights", "value": -40}));
        h.step();
        click_widget(&mut h, "button:curveReset", 1);
        let c = develop(&h).curve;
        assert_eq!(c, lcc_develop::ToneCurve::default());
    }
}

#[test]
fn point_curve_preset_dropdown_applies_and_saves() {
    let mut h = curve_open("master");
    click_widget(&mut h, "dropdown:curvePreset", 1);
    click_widget(&mut h, "curvePreset:Medium Contrast", 1);
    let c = develop(&h).curve;
    assert_eq!(c.master.len(), 5, "the preset's S-curve: {:?}", c.master);
    assert!(c.master[1].y < 0.25 && c.master[3].y > 0.75);

    exec(&mut h, "develop.curve", json!({"channel": "blue", "points": [[0.0, 0.08], [1.0, 1.0]]}));
    h.step();
    click_widget(&mut h, "dropdown:curvePreset", 1);
    click_widget(&mut h, "curvePresetMenu:save", 1);
    let mut dlg = h.app.ui.dialog.take().expect("a name prompt opens");
    match &mut dlg {
        crate::state::Dialog::TextPrompt { command, value, .. } => {
            assert_eq!(command, "curve.savePreset");
            *value = "Cool Shadows".into();
        }
        _ => panic!("a name prompt opens"),
    }
    let r = crate::panels::dialogs::confirm_dialog(&mut h.app, &dlg);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(h.app.session.curve_presets.len(), 1);

    click_widget(&mut h, "dropdown:curvePreset", 1);
    click_widget(&mut h, "curvePreset:Linear", 1);
    let c = develop(&h).curve;
    assert!(c.master.is_empty() && c.blue.is_empty());
    click_widget(&mut h, "dropdown:curvePreset", 1);
    click_widget(&mut h, "curvePreset:Cool Shadows", 1);
    assert_eq!(develop(&h).curve.blue.len(), 2);
}

#[test]
fn targeted_adjustment_announces_itself_and_esc_turns_it_off() {
    let mut h = curve_open("master");
    let r = h.request("ui.clickWidget", json!({"id": "icon:tat-curve"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.ui.tool, "tat:curve");
    assert!(h.app.ui.toast().is_some_and(|t| t.text.contains("Esc")), "{:?}", h.app.ui.toasts);
    let r = h.request("ui.key", json!({"key": "esc"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.ui.tool.is_empty(), "Esc turns the tool off: {:?}", h.app.ui.tool);
    assert!(matches!(h.app.ui.view, crate::state::ViewMode::Detail), "the first Esc only leaves the tool");
}

fn folded_regions() -> lcc_develop::ToneCurve {
    lcc_develop::ToneCurve { shadows: 90.0, darks: -80.0, lights: -70.0, highlights: 60.0, ..Default::default() }
}

#[test]
fn the_parametric_model_is_monotone_where_the_bare_sum_of_bumps_is_not() {
    let c = folded_regions();
    let raw = |x: f64| {
        let s = [0.0, c.split_shadows / 100.0, c.split_mid / 100.0, c.split_highlights / 100.0, 1.0];
        let amounts = [c.shadows, c.darks, c.lights, c.highlights];
        let mut d = 0.0;
        for i in 0..4 {
            let (a, b) = (s[i], s[i + 1]);
            let (ctr, half) = ((a + b) / 2.0, (b - a) * 0.75 + 0.05);
            let t = ((x - ctr) / half).clamp(-1.0, 1.0);
            d += amounts[i] / 100.0 * 0.22 * (0.5 + 0.5 * (t * std::f64::consts::PI).cos());
        }
        x + d * 4.0 * x * (1.0 - x)
    };
    assert!((0..=64).any(|i| raw(i as f64 / 64.0) < raw((i + 1) as f64 / 64.0)), "the shape folds back, or it proves nothing");
    let model = ParametricCurve::new(&c);
    let mut prev = f64::MIN;
    for i in 0..=256 {
        let y = model.at(i as f64 / 256.0);
        assert!(y >= prev - 1e-12, "the model never folds back, at {i}: {y} < {prev}");
        prev = y;
    }
}

#[test]
fn the_parametric_graph_paints_the_model_the_renderer_uses() {
    let mut h = curve_open("parametric");
    let c = folded_regions();
    for (control, value) in [("curve.shadows", c.shadows), ("curve.darks", c.darks), ("curve.lights", c.lights), ("curve.highlights", c.highlights)] {
        exec(&mut h, "develop.set", json!({"control": control, "value": value}));
    }
    h.step();
    h.step();
    let settings = develop(&h).curve;
    assert_eq!(settings, c, "the sliders hold the folded shape");
    let graph = curve_graph_rect(&mut h);
    let painted = painted_param_curve(&h, graph);
    let model = ParametricCurve::for_process(&c, Process::LATEST);
    let mut checked = 0;
    for i in 0..=24 {
        let x = i as f64 / 24.0;
        let want = model.at(x);
        let got = painted(x);
        assert!((got - want).abs() < 0.02, "the painted curve is the renderer's at {x}: painted {got}, model {want}");
        checked += 1;
    }
    assert_eq!(checked, 25);

    assert!(model.at(0.6) > model.at(0.3), "the region bumps still bend the curve");
}

#[test]
fn the_parametric_graph_shows_a_point_curve_preset_and_drags_over_it() {
    let mut h = curve_open("parametric");

    {
        let straight = painted_tone(&mut h, 0.25);
        assert!((straight - 0.25).abs() < 0.02, "a linear curve is the diagonal: {straight}");
        click_widget(&mut h, "dropdown:curvePreset", 1);
        click_widget(&mut h, "curvePreset:Medium Contrast", 1);
        let c = develop(&h).curve;
        assert_eq!((c.shadows, c.darks, c.lights, c.highlights), (0.0, 0.0, 0.0, 0.0), "the preset leaves the sliders alone");
        let (dark, light) = (painted_tone(&mut h, 0.25), painted_tone(&mut h, 0.75));
        assert!(dark < 0.22 && light > 0.78, "the line is the preset's S-curve: {dark} at 0.25, {light} at 0.75");
        let r = curve_graph_rect(&mut h);
        let painted = painted_param_curve(&h, r);
        let model = StackedCurve::new(&c, Process::LATEST);
        for i in 0..=24 {
            let x = i as f64 / 24.0;
            assert!((painted(x) - model.at(x)).abs() < 0.02, "the painted curve is the stacked one at {x}: {} vs {}", painted(x), model.at(x));
        }
    }

    {
        click_widget(&mut h, "dropdown:curvePreset", 1);
        click_widget(&mut h, "curvePreset:Medium Contrast", 1);
        h.step();
        let r = curve_graph_rect(&mut h);
        let c = develop(&h).curve;
        let model = StackedCurve::new(&c, Process::LATEST);
        let (x, fx) = (r[0] + 0.625 * r[2], 0.625);
        let y = r[1] + (1.0 - model.at(fx) as f32) * r[3];
        let to = y - 0.05 * r[3];

        let d = h.request("ui.drag", json!({"x": x, "y": y, "toX": x, "toY": to, "steps": 1}), T);
        assert_eq!(d["ok"], true, "{d}");
        h.step();
        let after = develop(&h).curve;
        assert!(after.lights > 0.0, "the Lights slider follows the line up: {}", after.lights);
        assert_eq!(after.master, c.master, "the preset is untouched");
        let want = ((r[1] + r[3] - to) / r[3]) as f64;
        let got = painted_tone(&mut h, fx);
        assert!((got - want).abs() < 0.01, "the line is where the pointer let go: {got} vs {want}");
    }
}

#[test]
fn the_stacked_curve_inverts_its_point_curve() {
    let master = [(0.0, 0.0), (0.25, 0.2), (0.5, 0.5), (0.75, 0.8), (1.0, 1.0)].map(|(x, y)| lcc_geom::Point::new(x, y)).to_vec();
    let c = lcc_develop::ToneCurve { master, ..Default::default() };
    let s = StackedCurve::new(&c, Process::LATEST);
    for i in 1..20 {
        let y = i as f64 / 20.0;
        let back = s.master_at(s.param_level(y));
        assert!((back - y).abs() < 1e-6, "the master curve takes param_level({y}) back to {y}: {back}");
    }
    assert_eq!(StackedCurve::new(&lcc_develop::ToneCurve::default(), Process::LATEST).param_level(0.3), 0.3, "no point curve, no change");
}

fn curve_graph_rect(h: &mut Headless) -> [f32; 4] {
    let r = h.request("ui.widgets", json!({"filter": "curve"}), T);
    let w = r["result"].as_array().unwrap().iter().find(|w| w["id"] == "curve").cloned().unwrap_or_else(|| panic!("curve widget on screen: {r}"));
    let v = w["rect"].as_array().unwrap();
    std::array::from_fn(|i| v[i].as_f64().unwrap() as f32)
}

fn painted_param_curve(h: &Headless, r: [f32; 4]) -> impl Fn(f64) -> f64 {
    let points = h
        .view
        .painted_shapes()
        .into_iter()
        .find_map(|s| match s {
            egui::Shape::Path(p) if p.points.len() > 32 && (p.stroke.width - 2.0).abs() < 0.1 => Some(p.points),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the parametric curve line is painted"));
    move |x: f64| {
        let want_x = r[0] + x as f32 * r[2];
        let q = points
            .iter()
            .min_by(|a, b| (a.x - want_x).abs().total_cmp(&(b.x - want_x).abs()))
            .copied()
            .unwrap_or_else(|| panic!("the curve has points"));
        ((r[1] + r[3] - q.y) / r[3]).clamp(0.0, 1.0) as f64
    }
}

fn painted_tone(h: &mut Headless, x: f64) -> f64 {
    h.step();
    h.step();
    let r = curve_graph_rect(h);
    painted_param_curve(h, r)(x)
}

const MID: f64 = 0.625;

#[test]
fn reset_undo_and_redo_move_the_sliders_and_the_graph_together() {
    let mut h = curve_open("parametric");

    {
        let straight = painted_tone(&mut h, MID);
        assert!((straight - MID).abs() < 0.02, "a fresh parametric curve is the diagonal: {straight}");
        exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 60}));
        let bent = painted_tone(&mut h, MID);
        assert!(bent > MID + 0.02, "the graph follows the slider up: {bent}");
        let undo_before = h.app.session.undo.len();
        click_widget(&mut h, "button:curveReset", 1);
        let c = develop(&h).curve;
        assert_eq!(c, lcc_develop::ToneCurve::default(), "Reset puts every slider and split back: {c:?}");
        let flat = painted_tone(&mut h, MID);
        assert!((flat - MID).abs() < 0.02, "and the graph is the diagonal again: {flat}");
        assert_eq!(h.app.session.undo.len(), undo_before + 1, "Reset is one undo step");
    }

    {
        exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 60}));
        let bent = painted_tone(&mut h, MID);
        assert!(bent > MID + 0.02, "the graph is bent: {bent}");
        click_widget(&mut h, "button:curveReset", 1);
        assert_eq!(develop(&h).curve, lcc_develop::ToneCurve::default(), "reset first");
        exec(&mut h, "edit.undo", json!({}));
        let c = develop(&h).curve;
        assert_eq!(c.lights, 60.0, "Undo brings the slider back: {c:?}");
        let again = painted_tone(&mut h, MID);
        assert!(again > MID + 0.02, "and the graph is bent with it, not left flat: {again}");

        exec(&mut h, "edit.redo", json!({}));
        assert_eq!(develop(&h).curve, lcc_develop::ToneCurve::default(), "redo restores the reset");
        let flat = painted_tone(&mut h, MID);
        assert!((flat - MID).abs() < 0.02, "the graph is flat with the sliders: {flat}");
    }
}

fn on_curve(r: [f32; 4], c: &lcc_develop::ToneCurve, fx: f32) -> [f32; 2] {
    let y = ParametricCurve::for_process(c, Process::LATEST).at(fx as f64);
    [r[0] + fx * r[2], r[1] + (1.0 - y as f32) * r[3]]
}

#[test]
fn dragging_the_curve_moves_the_region_slider() {
    let mut h = curve_open("parametric");
    exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 60}));
    h.step();
    let r = curve_graph_rect(&mut h);
    let c = develop(&h).curve;
    let undo_before = h.app.session.undo.len();

    let [x, y] = on_curve(r, &c, 0.625);
    let d = h.request("ui.drag", json!({"x": x, "y": y, "toX": x, "toY": y + 0.08 * r[3], "steps": 8}), T);
    assert_eq!(d["ok"], true, "{d}");
    h.step();
    let after = develop(&h).curve;
    assert!(after.lights < 60.0, "the Lights slider follows the line down: {}", after.lights);
    assert!(after.lights > 0.0, "and lands on a value, not at the bottom: {}", after.lights);
    assert_eq!((after.shadows, after.darks, after.highlights), (0.0, 0.0, 0.0), "the other regions stay put: {after:?}");
    assert_eq!(after.split_shadows, c.split_shadows, "and the splits are untouched");
    assert_eq!(h.app.session.undo.len(), undo_before + 1, "one undo step for the whole drag");

    let graph = curve_graph_rect(&mut h);
    let painted = painted_param_curve(&h, graph)(0.625);
    let before_level = ParametricCurve::for_process(&c, Process::LATEST).at(0.625);
    assert!(painted < before_level - 0.02, "the painted line followed the drag down: {painted} vs before {before_level}");

    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(develop(&h).curve, c, "undo restores the value the drag started from");
}

#[test]
fn the_region_dragged_is_the_one_under_the_pointer() {
    for (fx, control, region) in
        [(0.125_f32, "curve.shadows", 0usize), (0.375, "curve.darks", 1), (0.625, "curve.lights", 2), (0.875, "curve.highlights", 3)]
    {
        let mut h = curve_open("parametric");
        let r = curve_graph_rect(&mut h);
        let c = develop(&h).curve;
        assert_eq!(ParametricCurve::for_process(&c, Process::LATEST).region_at(fx as f64), region, "x = {fx} belongs to {control}");
        let [x, y] = on_curve(r, &c, fx);
        let d = h.request("ui.drag", json!({"x": x, "y": y, "toX": x, "toY": y - 0.06 * r[3], "steps": 6}), T);
        assert_eq!(d["ok"], true, "{d}");
        h.step();
        let after = develop(&h).curve;
        let moved = after.shadows + after.darks + after.lights + after.highlights;
        let want = match region {
            0 => after.shadows,
            1 => after.darks,
            2 => after.lights,
            _ => after.highlights,
        };
        assert!(want > 0.0, "grabbing at {fx} raises {control}: {after:?}");
        assert!((moved - want).abs() < 1e-9, "and nothing else moved: {after:?}");
    }
}

#[test]
fn hover_names_the_region_and_drags_off_the_line_or_sideways_change_nothing() {
    let mut h = curve_open("parametric");

    {
        exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 60}));
        h.step();
        let r = curve_graph_rect(&mut h);
        let [x, y] = on_curve(r, &develop(&h).curve, 0.625);
        let q = h.request("ui.move", json!({"x": x, "y": y}), T);
        assert_eq!(q["ok"], true, "{q}");
        h.step();
        assert_eq!(h.last_cursor, egui::CursorIcon::Grab, "the line offers a grab: {:?}", h.last_cursor);
        assert!(h.painted_text().iter().any(|t| t.contains("Lights")), "and names the slider it would move: {:?}", h.painted_text());

        let q = h.request("ui.move", json!({"x": x, "y": r[1] + 0.06 * r[3]}), T);
        assert_eq!(q["ok"], true, "{q}");
        h.step();
        assert_eq!(h.last_cursor, egui::CursorIcon::Default, "away from the line there is nothing to grab: {:?}", h.last_cursor);
    }

    {
        exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 40}));
        h.step();
        let before = develop(&h).curve;
        let undo = h.app.session.undo.len();
        let r = curve_graph_rect(&mut h);

        let d = h.request(
            "ui.drag",
            json!({"x": r[0] + 0.06 * r[2], "y": r[1] + 0.06 * r[3], "toX": r[0] + 0.2 * r[2], "toY": r[1] + 0.3 * r[3], "steps": 6}),
            T,
        );
        assert_eq!(d["ok"], true, "{d}");
        h.step();
        assert_eq!(develop(&h).curve, before, "no control moved");
        assert_eq!(h.app.session.undo.len(), undo, "and no undo step was made");
    }

    {
        exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 0}));
        exec(&mut h, "develop.set", json!({"control": "curve.darks", "value": 60}));
        h.step();
        let before = develop(&h).curve;
        assert_eq!(before.darks, 60.0);
        assert_eq!(before.lights, 0.0);
        let r = curve_graph_rect(&mut h);
        let [x, y] = on_curve(r, &before, 0.51);

        let d = h.request("ui.drag", json!({"x": x, "y": y, "toX": x + 20.0, "toY": y, "steps": 6}), T);
        assert_eq!(d["ok"], true, "{d}");
        h.step();
        let after = develop(&h).curve;
        assert_eq!(after.lights, 0.0, "horizontal motion preserves Lights=0: {}", after.lights);
        assert_eq!(after.darks, 60.0, "Darks is preserved: {}", after.darks);
        assert_eq!(after, before, "horizontal drag changes nothing: {after:?}");
    }
}

#[test]
fn a_curve_level_and_its_amount_are_inverses() {
    let c = lcc_develop::ToneCurve { shadows: 20.0, lights: 40.0, ..Default::default() };
    for process in [Process::V7, Process::LATEST] {
        let model = ParametricCurve::for_process(&c, process);
        for region in 0..4 {
            let centre = model.region_x(region);
            // the region's window centre, and a point off-centre inside the same window
            for x in [centre, centre + (model.split_x(region) - centre) * 0.5] {
                for amount in [-100.0, -40.0, 0.0, 30.0, 100.0] {
                    let level = model.handle_level_at(region, amount, x);
                    let back = model.amount_at_level(region, level, x);
                    // where V16's curve is pinned at white or black several amounts give the level: any of them will do
                    let same = (model.handle_level_at(region, back, x) - level).abs() < 2e-3;
                    assert!((back - amount).abs() <= 1.0 || same, "region {region} at {x}: {amount} → {level} → {back}");
                }
            }
        }
        let centre = model.region_x(3);
        // V16's Highlights reach white before +100: any amount that puts the line there is the answer
        let (hi, lo) = (model.amount_at_level(3, 1.0, centre), model.amount_at_level(3, 0.0, centre));
        assert!(hi == 100.0 || (model.handle_level_at(3, hi, centre) - 1.0).abs() < 2e-3, "a level above the region's reach saturates high: {hi}");
        assert!(
            lo == -100.0 || model.handle_level_at(3, lo, centre) <= model.handle_level_at(3, -100.0, centre) + 2e-3,
            "and one below saturates low: {lo}"
        );
    }
}

#[test]
fn the_four_regions_tile_the_graph() {
    let model = ParametricCurve::new(&lcc_develop::ToneCurve::default());
    assert_eq!(model.region_at(0.0), 0, "black is the darkest region");
    assert_eq!(model.region_at(1.0), 3, "white is the lightest");
    assert_eq!(model.region_at(0.2), 0, "below the first split");
    assert_eq!(model.region_at(0.3), 1, "between the first two splits");
    assert_eq!(model.region_at(0.6), 2);
    assert_eq!(model.region_at(0.8), 3);
    let mut prev = model.region_at(0.0);
    for i in 0..=100 {
        let r = model.region_at(i as f64 / 100.0);
        assert!(r >= prev, "the regions never go backwards: {r} after {prev}");
        prev = r;
    }
}

fn mask_curve_open() -> (Headless, u32) {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 2600.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "panel.masking", json!({}));
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    let mask = h.app.session.active_mask.expect("the new mask is selected");
    h.step();
    h.step();
    click_widget(&mut h, "flyout:maskCurve", 1);
    h.step();
    (h, mask)
}

fn mask_curve(h: &Headless, id: u32) -> lcc_develop::PointCurves {
    develop(h).masks.iter().find(|m| m.id == id).expect("the mask").curve.clone()
}

#[test]
fn a_masks_curve_editor_edits_presets_and_resets_that_masks_curve_only() {
    let (mut h, mask) = mask_curve_open();

    {
        assert!(h.app.ui.flyout_open("maskCurve"), "the Curve flyout opens");
        let r = h.request("ui.widgets", json!({"filter": "maskCurve"}), T);
        let ids: Vec<String> = r["result"].as_array().unwrap().iter().filter_map(|w| w["id"].as_str().map(str::to_string)).collect();
        for id in ["maskCurve", "maskCurveChannel:master", "maskCurveChannel:red", "maskCurveChannel:green", "maskCurveChannel:blue"] {
            assert!(ids.iter().any(|x| x == id), "{id} on screen: {ids:?}");
        }
        assert!(!ids.iter().any(|x| x == "maskCurveChannel:parametric"), "no parametric curve in a mask: {ids:?}");

        let r = h.request("ui.widgets", json!({"filter": "maskCurve"}), T);
        let side = r["result"].as_array().unwrap().iter().find(|w| w["id"] == "maskCurve").unwrap()["rect"][2].as_f64().unwrap();
        let undo_before = h.app.session.undo.len();
        let r = h.request("ui.dragWidget", json!({"id": "maskCurve", "fx": 0.5, "fy": 0.5, "dx": 0.0, "dy": -0.2 * side, "steps": 12}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let c = pts(&mask_curve(&h, mask).master);
        assert_eq!(c.len(), 3, "{c:?}");
        assert!((c[1].0 - 0.5).abs() < 0.03 && (c[1].1 - 0.7).abs() < 0.03, "{c:?}");
        assert_eq!(h.app.session.undo.len(), undo_before + 1, "one undo step per drag");
        assert_eq!(develop(&h).curve, lcc_develop::ToneCurve::default(), "the Tone Curve stays linear");

        click_widget(&mut h, "maskCurveChannel:red", 1);
        assert_eq!(h.app.ui.mask_curve_channel, "red");
        assert_eq!(h.app.ui.curve_channel, "parametric", "the Tone Curve's channel is remembered apart");
        exec(&mut h, "develop.curve", json!({"channel": "red", "points": S_CURVE, "mask": mask}));
        h.step();
        click_widget(&mut h, "maskCurveChannel:red", 2);
        let c = mask_curve(&h, mask);
        assert!(c.red.is_empty() && c.master.len() == 3, "only red resets: {c:?}");
    }

    {
        click_widget(&mut h, "dropdown:maskCurvePreset", 1);
        click_widget(&mut h, "maskCurvePreset:Strong Contrast", 1);
        let c = mask_curve(&h, mask);
        assert_eq!(c.master.len(), 5, "the preset's S-curve: {c:?}");
        assert!(develop(&h).curve.master.is_empty(), "applied to the mask, not the photo");

        exec(&mut h, "develop.curve", json!({"channel": "blue", "points": [[0.0, 0.08], [1.0, 1.0]], "mask": mask}));
        h.step();
        click_widget(&mut h, "dropdown:maskCurvePreset", 1);
        click_widget(&mut h, "maskCurvePresetMenu:save", 1);
        let mut dlg = h.app.ui.dialog.take().expect("a name prompt opens");
        match &mut dlg {
            crate::state::Dialog::TextPrompt { command, value, params, .. } => {
                assert_eq!(command, "curve.savePreset");
                assert_eq!(params["mask"], mask, "{params}");
                *value = "Mask Look".into();
            }
            _ => panic!("a name prompt opens"),
        }
        let r = crate::panels::dialogs::confirm_dialog(&mut h.app, &dlg);
        assert!(r.is_ok(), "{r:?}");
        h.step();
        let saved = h.app.session.curve_presets.iter().find(|p| p.name == "Mask Look").expect("saved").clone();
        assert_eq!((saved.master.len(), saved.blue.len()), (5, 2));

        click_widget(&mut h, "button:maskCurveReset", 1);
        assert!(mask_curve(&h, mask).is_empty());
    }
}

fn type_into(h: &mut Headless, field: &str, text: &str) {
    click_widget(h, field, 1);
    for key in ["a", "Backspace"] {
        let r = h.request("ui.key", json!({"key": key, "cmd": key == "a"}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    let r = h.request("ui.text", json!({"text": text}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.key", json!({"key": "Enter"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}
