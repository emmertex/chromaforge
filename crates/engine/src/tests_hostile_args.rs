//! Hostile arguments to the develop and mask commands (what MCP, the control channel and the CLI forward
//! unchecked) are errors that change nothing: no panic, no edit, and no other mask or photo acted on in
//! their place (a mask id of 2^32 + k used to alias mask k).

use serde_json::{Value, json};

use crate::Session;

fn state(s: &Session) -> (Value, Option<u32>) {
    let id = s.active().unwrap();
    (serde_json::to_value(&*s.develop_of(id).unwrap()).unwrap(), s.active_mask)
}

#[test]
fn hostile_develop_and_mask_arguments_error_and_change_nothing() {
    let mut s = Session::with_demo();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    s.execute("mask.select", &json!({"id": 2})).unwrap();
    let before = state(&s);
    let mut table: Vec<(&str, Value)> = vec![
        ("develop.set", json!({"values": {"light.exposure": "1"}})),
        ("develop.set", json!({"values": {"light.exposure": null}})),
        ("develop.set", json!({"values": {"light.exposure": [1]}})),
        ("develop.set", json!({"values": {"no.such": 1}})),
        ("develop.set", json!({"values": []})),
        ("develop.set", json!({"control": "light.exposure", "value": "high"})),
        ("develop.set", json!({"control": 7, "value": 1})),
        ("develop.set", json!(null)),
    ];
    // Ids that are not a mask: out of u32 range (aliasing mask 1 or 2), negative, fractional, text, list.
    for bad in [json!(4_294_967_297u64), json!(4_294_967_298u64), json!(-1), json!(1.5), json!("1"), json!([1]), json!(true)] {
        table.push(("mask.select", json!({"id": bad})));
        table.push(("mask.delete", json!({"id": bad})));
        table.push(("mask.rename", json!({"id": bad, "name": "x"})));
        table.push(("mask.invert", json!({"id": bad})));
        table.push(("mask.visible", json!({"id": bad, "visible": false})));
        table.push(("mask.move", json!({"id": bad, "to": 0})));
        table.push(("mask.adjust", json!({"id": bad, "values": {"light.exposure": 1.0}})));
        table.push(("mask.brushStroke", json!({"id": bad, "points": [[0.1, 0.1], [0.2, 0.2]]})));
    }
    for (cmd, params) in &table {
        let e = s.execute(cmd, params).err().unwrap_or_else(|| panic!("{cmd} {params} must be refused"));
        assert!(!e.to_string().is_empty(), "{cmd} {params}: empty error");
        assert_eq!(state(&s), before, "{cmd} {params} changed the session");
    }
    // Out-of-range numbers are clamped to the control's range, never stored as given.
    for v in [1e308, -1e308, 1e19] {
        s.execute("develop.set", &json!({"values": {"light.exposure": v}})).unwrap();
        let ev = s.develop_of(s.active().unwrap()).unwrap().light.exposure;
        assert!((-5.0..=5.0).contains(&ev), "{v} stored as {ev}");
    }
}

/// The numbers of a mask shape given to a command (`mask.add`, `mask.addComponent`, `mask.update`: MCP, the control channel,
/// plug-ins) are held to the ranges the renderer uses them in, as a settings document is: `lo: 1e300` became infinity in
/// the per-pixel arithmetic and the mask's alpha NaN. Values at the ends are kept, values past them held, one inside kept.
#[test]
fn mask_shape_numbers_from_a_command_are_held_to_the_renderers_ranges() {
    use lcc_develop::{MASK_POINT_LIMIT, MASK_RADIUS_LIMIT, MaskShape};
    let mut s = Session::with_demo();
    let shape_of = |s: &Session, mask: usize, comp: usize| {
        let d = s.develop_of(s.active().unwrap()).unwrap();
        d.masks[mask].components[comp].shape.clone()
    };
    // a luminance range: bounds and falloffs 0..1
    s.execute("mask.add", &json!({"kind": "luminanceRange", "lo": 1e300, "hi": -1e300, "loFeather": 1e300, "hiFeather": -5.0})).unwrap();
    assert_eq!(shape_of(&s, 0, 0), MaskShape::LuminanceRange { lo: 1.0, hi: 0.0, lo_feather: 1.0, hi_feather: 0.0 });
    s.execute("mask.add", &json!({"kind": "luminanceRange", "lo": 0.25, "hi": 1.0, "loFeather": 0.0, "hiFeather": 1.0})).unwrap();
    assert_eq!(
        shape_of(&s, 1, 0),
        MaskShape::LuminanceRange { lo: 0.25, hi: 1.0, lo_feather: 0.0, hi_feather: 1.0 },
        "in range, and at the ends: kept"
    );
    // a value that is not a number (null: JSON has no NaN) is the command's own default, not a number in the mask
    s.execute("mask.add", &json!({"kind": "luminanceRange", "lo": null})).unwrap();
    assert_eq!(shape_of(&s, 2, 0), MaskShape::LuminanceRange { lo: 0.6, hi: 1.0, lo_feather: 0.1, hi_feather: 0.1 });
    // a radial: the centre within MASK_POINT_LIMIT, radii 0..=MASK_RADIUS_LIMIT, Feather 0..100, the angle within a turn
    s.execute("mask.add", &json!({"kind": "radial", "center": [1e300, -1e300], "rx": 1e300, "ry": -3.0, "feather": 500.0, "angle": 1e300})).unwrap();
    let MaskShape::Radial { center, rx, ry, angle, feather, .. } = shape_of(&s, 3, 0) else { panic!("a radial") };
    assert_eq!((center.x, center.y), (MASK_POINT_LIMIT, -MASK_POINT_LIMIT));
    assert_eq!((rx, ry, feather), (MASK_RADIUS_LIMIT, 0.0, 100.0));
    assert!(angle.is_finite() && angle.abs() < 360.0, "{angle}");
    // just inside and just past the limits
    s.execute("mask.add", &json!({"kind": "radial", "center": [16.0, 16.0000001], "rx": 64.0, "ry": 64.0000001})).unwrap();
    let MaskShape::Radial { center, rx, ry, .. } = shape_of(&s, 4, 0) else { panic!("a radial") };
    assert_eq!((center.x, center.y, rx, ry), (16.0, 16.0, 64.0, 64.0));
    // a gradient's points
    s.execute("mask.add", &json!({"kind": "linear", "start": [1e300, 0.5], "end": [-1e300, 1e300]})).unwrap();
    let MaskShape::Linear { start, end } = shape_of(&s, 5, 0) else { panic!("a linear") };
    assert_eq!((start.x, start.y, end.x, end.y), (MASK_POINT_LIMIT, 0.5, -MASK_POINT_LIMIT, MASK_POINT_LIMIT));
    // a component added to a mask, and a shape set on one, go through the same hold
    s.execute("mask.addComponent", &json!({"id": 1, "op": "add", "kind": "radial", "rx": 1e300, "ry": 0.1})).unwrap();
    let MaskShape::Radial { rx, ry, .. } = shape_of(&s, 0, 1) else { panic!("a radial") };
    assert_eq!((rx, ry), (MASK_RADIUS_LIMIT, 0.1));
    let wide = json!({"kind": "luminanceRange", "lo": 1e300, "hi": 0.5, "lo_feather": 0.1, "hi_feather": 1e300});
    s.execute("mask.update", &json!({"id": 2, "component": 0, "shape": wide})).unwrap();
    assert_eq!(shape_of(&s, 1, 0), MaskShape::LuminanceRange { lo: 1.0, hi: 0.5, lo_feather: 0.1, hi_feather: 1.0 });
}

/// Audit ENG-10: the commands refuse the mask or part past the limits, in plain words, instead of the catalog silently
/// cutting the newest one later.
#[test]
fn masks_and_parts_past_the_limits_are_refused_not_cut() {
    let mut s = Session::with_demo();
    for _ in 0..lcc_develop::MAX_MASKS {
        s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    }
    let before = state(&s);
    let e = s.execute("mask.add", &json!({"kind": "radial"})).unwrap_err().to_string();
    assert!(e.contains("at most"), "{e}");
    assert_eq!(state(&s), before, "nothing changed");
    s.execute("mask.deleteAll", &json!({})).unwrap();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    for _ in 1..lcc_develop::MAX_MASK_COMPONENTS {
        s.execute("mask.addComponent", &json!({"op": "add", "kind": "radial"})).unwrap();
    }
    let before = state(&s);
    let e = s.execute("mask.addComponent", &json!({"op": "add", "kind": "radial"})).unwrap_err().to_string();
    assert!(e.contains("at most"), "{e}");
    assert_eq!(state(&s), before);
}

/// Review b64b #143: `mask.duplicate`, a brush stroke that would make a new mask and `mask.component` duplicate went past the limits (the
/// catalog then cut the LAST mask, or the new one the selection pointed at, without a word). They are refused like `mask.add`, and the
/// last copy below the limit still works.
#[test]
fn duplicating_and_painting_past_the_mask_limits_is_refused_not_cut() {
    let mut s = Session::with_demo();
    for _ in 0..lcc_develop::MAX_MASKS - 1 {
        s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    }
    let stroke = json!({"points": [[0.1, 0.1], [0.2, 0.2]]});
    // one below the limit: the copy is made, and now the photo holds the most it may
    s.execute("mask.duplicate", &json!({})).unwrap();
    assert_eq!(s.develop_of(s.active().unwrap()).unwrap().masks.len(), lcc_develop::MAX_MASKS);
    let before = state(&s);
    let last = s.develop_of(s.active().unwrap()).unwrap().masks.last().map(|m| m.id);
    for params in [json!({}), json!({"invert": true}), json!({"id": 1})] {
        let e = s.execute("mask.duplicate", &params).unwrap_err().to_string();
        assert!(e.contains("at most"), "{params}: {e}");
        assert_eq!(state(&s), before, "{params} changed the session");
    }
    // a stroke with no mask to go into would start a new one: refused, the next-mask settings untouched
    s.active_mask = None;
    let before = state(&s);
    let e = s.execute("mask.brushStroke", &stroke).unwrap_err().to_string();
    assert!(e.contains("at most"), "{e}");
    assert_eq!(state(&s), before);
    assert_eq!(s.develop_of(s.active().unwrap()).unwrap().masks.last().map(|m| m.id), last, "no mask was cut");
    // a stroke into an existing mask is still fine at the limit
    s.execute("mask.brushStroke", &json!({"id": 1, "points": [[0.1, 0.1], [0.2, 0.2]]})).unwrap();

    // parts: one below the limit duplicates, at it the duplicate (and a stroke that would add a Brush part) is refused
    s.execute("mask.deleteAll", &json!({})).unwrap();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    for _ in 1..lcc_develop::MAX_MASK_COMPONENTS - 1 {
        s.execute("mask.addComponent", &json!({"op": "add", "kind": "radial"})).unwrap();
    }
    s.execute("mask.component", &json!({"component": 0, "action": "duplicate"})).unwrap();
    let before = state(&s);
    for k in [0, 1, lcc_develop::MAX_MASK_COMPONENTS - 1] {
        let e = s.execute("mask.component", &json!({"component": k, "action": "duplicate"})).unwrap_err().to_string();
        assert!(e.contains("at most"), "{k}: {e}");
        assert_eq!(state(&s), before, "duplicating part {k} changed the session");
    }
    let e = s.execute("mask.brushStroke", &stroke).unwrap_err().to_string();
    assert!(e.contains("at most"), "{e}");
    assert_eq!(state(&s), before);
}

/// Audit ENG-12: a malformed `id` to mask.adjust is refused, not taken for "no mask named" (which would have set the
/// next mask's settings instead).
#[test]
fn mask_adjust_with_a_malformed_id_is_refused_and_sets_nothing() {
    let mut s = Session::with_demo();
    for id in [json!("x"), json!(-1), json!(1.5), json!(1u64 << 33)] {
        let e = s.execute("mask.adjust", &json!({"id": id, "values": {"exposure": 1.0}}));
        assert!(e.is_err(), "{id}: {e:?}");
        assert!(!s.mask_next_set && s.mask_next.exposure == 0.0, "{id}: the next mask's settings changed");
    }
}

/// A luminance or depth range made or updated with numbers outside 0..1 keeps its ends and feathers
/// inside the range: the render and the handles never see 5 or -3.
#[test]
fn range_masks_keep_their_ends_and_feathers_inside_zero_to_one() {
    use lcc_develop::MaskShape;
    let mut s = Session::with_demo();
    s.execute("mask.add", &json!({"kind": "luminanceRange", "lo": 5.0, "hi": -3.0, "loFeather": 9.0, "hiFeather": -1.0})).unwrap();
    let shape = |s: &Session| s.develop_of(s.active().unwrap()).unwrap().masks[0].components[0].shape.clone();
    let MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather } = shape(&s) else { panic!("luminance range") };
    assert!((0.0..=1.0).contains(&lo) && (0.0..=1.0).contains(&hi), "{lo} {hi}");
    assert!((0.0..=1.0).contains(&lo_feather) && (0.0..=1.0).contains(&hi_feather));
    let wild = MaskShape::LuminanceRange { lo: -2.0, hi: 9.0, lo_feather: 7.0, hi_feather: -4.0 };
    s.execute("mask.update", &json!({"shape": wild})).unwrap();
    let MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather } = shape(&s) else { panic!("luminance range") };
    for v in [lo, hi, lo_feather, hi_feather] {
        assert!((0.0..=1.0).contains(&v), "{v}");
    }
}
