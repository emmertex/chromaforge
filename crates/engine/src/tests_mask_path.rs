//! Path masks (#1613): drawn anchor by anchor or traced as a lasso, edited, and rendered where they were drawn.

use lcc_develop::MaskShape;
use serde_json::json;

use crate::Session;

fn path_nodes(s: &Session) -> Vec<lcc_develop::PathNode> {
    let id = s.active().unwrap();
    let d = s.develop_of(id).unwrap();
    let m = d.masks.iter().find(|m| Some(m.id) == s.active_mask).unwrap();
    match &m.components.iter().rev().find(|c| matches!(c.shape, MaskShape::Path { .. })).unwrap().shape {
        MaskShape::Path { nodes, .. } => nodes.clone(),
        _ => panic!("a path"),
    }
}

/// Mean brightness of the render's pixels inside `[x0, y0, x1, y1]` (fractions of the render).
fn mean(img: &lcc_raster::Rgba8, r: [f64; 4]) -> f64 {
    let (w, h) = (img.width, img.height);
    let (x0, y0, x1, y1) = ((r[0] * w as f64) as usize, (r[1] * h as f64) as usize, (r[2] * w as f64) as usize, (r[3] * h as f64) as usize);
    let mut sum = 0.0;
    let mut n = 0.0;
    for y in y0..y1 {
        for x in x0..x1 {
            let p = img.data[y * w + x];
            sum += f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2]);
            n += 3.0;
        }
    }
    sum / n
}

#[test]
fn points_placed_one_by_one_make_a_mask_that_brightens_only_its_inside() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let before = s.render_now(id, 300, 200).unwrap().image;
    s.execute("mask.select", &json!({"id": null})).unwrap();
    for at in [[0.1, 0.1], [0.45, 0.1], [0.45, 0.45], [0.1, 0.45]] {
        s.execute("mask.pathPoint", &json!({"at": at})).unwrap();
    }
    assert_eq!(path_nodes(&s).len(), 4);
    s.execute("mask.adjust", &json!({"values": {"exposure": 2.0}})).unwrap();
    let after = s.render_now(id, 300, 200).unwrap().image;
    // the square is in the top-left quarter (the demo photo is not cropped)
    assert!(mean(&after, [0.15, 0.15, 0.4, 0.4]) > mean(&before, [0.15, 0.15, 0.4, 0.4]) + 10.0);
    let far = [0.6, 0.6, 0.9, 0.9];
    assert!((mean(&after, far) - mean(&before, far)).abs() < 1.0);
}

#[test]
fn anchors_move_curve_straighten_undo_and_clear() {
    let mut s = Session::with_demo();
    s.execute("mask.add", &json!({"kind": "path", "points": [[0.2, 0.2], [0.8, 0.2], [0.5, 0.8]]})).unwrap();
    s.execute("mask.pathMove", &json!({"index": 0, "out": [0.1, -0.1]})).unwrap();
    let n = path_nodes(&s);
    assert_eq!((n[0].h_out.x, n[0].h_in.x), (0.1, -0.1), "a handle drags its twin opposite");
    s.execute("mask.pathMove", &json!({"index": 0, "in": [0.0, 0.2], "mirror": false})).unwrap();
    let n = path_nodes(&s);
    assert_eq!((n[0].h_out.x, n[0].h_in.y), (0.1, 0.2), "Alt drags one handle alone");
    s.execute("mask.pathMove", &json!({"index": 1, "at": [0.9, 0.3]})).unwrap();
    assert_eq!(path_nodes(&s)[1].at.x, 0.9);
    s.execute("mask.pathPoint", &json!({"at": [0.5, 0.1], "insert": 0})).unwrap();
    assert_eq!(path_nodes(&s)[1].at.x, 0.5, "inserted on the first edge");
    s.execute("mask.pathStraighten", &json!({})).unwrap();
    assert!(path_nodes(&s).iter().all(|n| !n.is_curved()));
    let r = s.execute("mask.pathRemovePoint", &json!({})).unwrap();
    assert_eq!(r["result"], 3);
    s.execute("mask.pathClear", &json!({})).unwrap();
    assert!(path_nodes(&s).is_empty());
    assert!(s.execute("mask.pathRemovePoint", &json!({})).is_err());
}

#[test]
fn a_lasso_subtracts_from_a_mask_as_a_new_path_part() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    s.execute("mask.add", &json!({"kind": "radial", "rx": 0.4, "ry": 0.4})).unwrap();
    let trace: Vec<[f64; 2]> =
        (0..200).map(|i| i as f64 / 200.0 * std::f64::consts::TAU).map(|a| [0.5 + 0.1 * a.cos(), 0.5 + 0.1 * a.sin()]).collect();
    let r = s.execute("mask.pathLasso", &json!({"points": trace, "op": "subtract"})).unwrap();
    assert_eq!(r["component"], 1);
    let d = s.develop_of(id).unwrap();
    let c = &d.masks[0].components[1];
    assert_eq!(c.op, lcc_develop::MaskOp::Subtract);
    assert!(matches!(&c.shape, MaskShape::Path { nodes, .. } if nodes.len() >= 3));
}

#[test]
fn hostile_path_commands_are_refused_or_held_in_range() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    assert!(s.execute("mask.pathPoint", &json!({})).is_err());
    assert!(s.execute("mask.pathPoint", &json!({"at": ["x", 1]})).is_err());
    assert!(s.execute("mask.pathLasso", &json!({"points": [[0.1, 0.1]]})).is_err());
    assert!(s.execute("mask.pathMove", &json!({"index": 0})).is_err());
    s.execute(
        "mask.add",
        &json!({"kind": "path", "points": [[1e300, -1e300], [0.5, 0.5], [0.2, 0.9]], "feather": 1e9, "grow": -1e9, "density": f64::MAX}),
    )
    .unwrap();
    assert!(s.execute("mask.pathPoint", &json!({"at": [0.5, 0.5], "insert": 99})).is_err());
    assert!(s.execute("mask.pathMove", &json!({"index": 99, "at": [0.5, 0.5]})).is_err());
    s.execute("mask.pathMove", &json!({"index": 0, "out": [1e308, 1e308]})).unwrap();
    let d = s.develop_of(id).unwrap();
    let MaskShape::Path { nodes, feather, grow, density } = &d.masks[0].components[0].shape else { panic!("a path") };
    assert!(nodes.iter().all(|n| n.at.x.abs() <= 16.0 && n.h_out.x.abs() <= 32.0));
    assert_eq!((*feather, *grow, *density), (100.0, -100.0, 100.0));
    // a component that is not a path is refused
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    assert!(s.execute("mask.pathPoint", &json!({"at": [0.5, 0.5], "component": 0})).is_err());
    assert!(s.render_now(id, 120, 80).is_ok());
}
