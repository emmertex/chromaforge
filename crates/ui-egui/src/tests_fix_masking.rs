//! The Masking panel's fixes of review b64b, first half (the one table of mask kinds, the component indexes and range
//! commands, the section header, the brush and overlay sliders, and the failures the panel now tells of).

use std::collections::BTreeMap;
use std::time::Duration;

use lcc_develop::MaskShape;
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::icons::Icon;
use crate::panels::masking::{self, KINDS, Start};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn app() -> LccApp {
    LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() })
}

/// The Masking panel of the demo photo on the photo (the loupe), in the layout asked for.
fn masking_panel(compact: bool) -> Headless {
    let mut a = app();
    a.ui.settings.compact_layout = compact;
    let mut h = Headless::new(a, [1200.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "moduleBar": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "panel.masking"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h
}

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn develop(h: &Headless) -> lcc_develop::DevelopSettings {
    let id = h.app.session.active().expect("active photo");
    (*h.app.session.develop_of(id).unwrap_or_default()).clone()
}

fn pointer(h: &mut Headless, events: Value) {
    let r = h.request("ui.pointer", json!({"events": events}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

fn widgets(h: &Headless, prefix: &str) -> Vec<String> {
    let mut v: Vec<String> = h.app.widgets.iter().filter(|(id, _)| id.starts_with(prefix)).map(|(id, _)| id.replace(prefix, "")).collect();
    v.dedup();
    v
}

/// The catalog (the English words as keys) of one language, the fork's messages over the base ones.
fn catalog(code: &str) -> BTreeMap<String, String> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("locales");
    let read = |path: std::path::PathBuf| -> BTreeMap<String, String> {
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap_or_default()
    };
    let mut messages = read(dir.join(format!("{code}.json")));
    messages.extend(read(dir.join("fork").join(format!("{code}.json"))));
    messages.extend(read(dir.join(format!("{code}-formats.json"))));
    messages
}

/// A shape of each kind of component, to ask the table what kind a shape is.
fn shapes() -> Vec<(&'static str, MaskShape)> {
    let seg = None;
    vec![
        ("brush", MaskShape::Brush { strokes: Vec::new() }),
        ("linear", MaskShape::Linear { start: Default::default(), end: Default::default() }),
        ("radial", MaskShape::Radial { center: Default::default(), rx: 0.1, ry: 0.1, angle: 0.0, feather: 50.0, invert: false }),
        ("path", MaskShape::Path { nodes: Vec::new(), feather: 0.0, grow: 0.0, density: 100.0 }),
        ("colorRange", MaskShape::ColorRange { samples: Vec::new(), refine: 50.0, areas: Vec::new() }),
        ("luminanceRange", MaskShape::LuminanceRange { lo: 0.0, hi: 1.0, lo_feather: 0.1, hi_feather: 0.1 }),
        ("depthRange", MaskShape::DepthRange { lo: 0.0, hi: 1.0, feather: 0.1 }),
        ("subject", MaskShape::Subject),
        ("sky", MaskShape::Sky),
        ("background", MaskShape::Background),
        ("object", MaskShape::Object { hint: Vec::new(), exclude: Vec::new(), seg: seg.clone(), detail: Vec::new(), edge: 0.0 }),
        ("prompt", MaskShape::Prompt { text: "sky".into(), seg: seg.clone(), detail: Vec::new(), edge: 0.0 }),
        ("people", MaskShape::People { person: 0, parts: Vec::new(), who: None, seg: seg.clone() }),
        ("landscape", MaskShape::Landscape { class: "water".into() }),
        ("concept", MaskShape::Concept { name: "Wedding dress".into(), seg }),
    ]
}

// the parity test over the one table of mask kinds (#53 #54 #81 #85 #145 #205)
#[test]
fn the_kind_table_says_the_same_to_every_place_that_reads_it() {
    // every kind is found by its id, once, and a shape of the kind reads back as it
    let mut seen = std::collections::BTreeSet::new();
    for k in KINDS.iter() {
        assert!(seen.insert(k.id), "{} twice", k.id);
        assert_eq!(masking::kind_of_id(k.id).map(|f| f.id), Some(k.id));
        assert_eq!(masking::kind_icon(k.id), k.icon, "{}: the tile and the list share the icon", k.id);
    }
    for (id, shape) in shapes() {
        let k = masking::kind_of_shape(&shape);
        assert_eq!(k.id, id, "{shape:?}");
        assert_eq!(masking::kind_label(&shape), (k.row, k.icon));
    }
    assert_eq!(shapes().len(), KINDS.len() - 1, "every kind but Lasso (an outline is a Path) has a shape here");
    // what a kind's tile does, and what its component works with on the photo
    for k in KINDS.iter() {
        if let Some(tool) = k.tool {
            assert!(masking::is_mask_tool(tool), "{}: its tool {tool} is a mask tool", k.id);
        }
        assert!(!k.arms || k.tool.is_some(), "{} arms a tool it does not have", k.id);
        if k.start == Start::Arm {
            assert!(masking::arm_hint(k.id).is_some(), "{} arms but says nothing", k.id);
        }
        assert!(masking::arm_hint(k.id).is_none() || k.start == Start::Arm, "{} says a hint it never shows", k.id);
    }
    assert!(masking::is_mask_tool(masking::LUM_ARM) && masking::is_mask_tool(masking::LUM_PICK), "both spellings of the luminance tool");
    assert!(!masking::is_mask_tool("") && !masking::is_mask_tool("crop"));
    // the combine menus leave out what cannot combine by Intersect, and no more
    let brush = masking::kind_of_id("brush").expect("brush");
    assert!(!brush.intersects && KINDS.iter().filter(|k| !k.intersects).count() == 1);
    // the words are in every catalog: the scan of the sources cannot see a table's text
    let words: Vec<&str> = KINDS.iter().flat_map(|k| [k.tile, k.menu, k.row]).collect();
    let mut missing = Vec::new();
    for l in crate::i18n::Locale::ALL.iter().filter(|l| **l != crate::i18n::Locale::En) {
        let c = catalog(l.code());
        missing.extend(words.iter().filter(|w| !c.contains_key(**w)).map(|w| format!("{}: {w}", l.code())));
    }
    assert!(missing.is_empty(), "words missing from catalogs: {missing:?}");
}

// #53: the tiles, and the two combine menus, are the table's kinds in its order, in both layouts
#[test]
fn the_tiles_and_the_menus_are_the_tables_kinds_in_both_layouts() {
    let want: Vec<String> = masking::offered().map(|k| k.id.to_string()).collect();
    for compact in [false, true] {
        let mut h = masking_panel(compact);
        assert_eq!(widgets(&h, "maskNew:"), want, "tiles, compact: {compact}");
        exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
        h.step();
        let menu = widgets(&h, "maskNew:");
        assert_eq!(menu, want, "tiles with a mask, compact: {compact}");
    }
}

// #139 (Q1 a): a Remembered component shows the Tag and "Remembered" in the list as the tile does
#[test]
fn a_remembered_component_is_a_tag_in_the_list_as_on_its_tile() {
    let shape = MaskShape::Concept { name: "Wedding dress".into(), seg: None };
    assert_eq!(masking::kind_label(&shape), ("Remembered", Icon::Tag));
    let tile = masking::offered().find(|k| k.id == "concept").expect("a Remembered tile");
    assert_eq!((tile.tile, tile.icon), ("Remembered", Icon::Tag));
}

// #73: Pick lights, and picks, after Add Luminance Range (it was armed as `luminanceRange`; only `lumRange` picked)
#[test]
fn add_luminance_range_arms_the_picker_the_pick_button_shows() {
    let mut h = masking_panel(false);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
    h.step();
    exec(&mut h, "mask.startComponent", json!({"kind": "luminanceRange", "op": "add"}));
    h.step();
    assert!(masking::lum_picking(&h.app), "the Pick button is lit: tool {:?}", h.app.ui.tool);
    let range = |h: &Headless| match &develop(h).masks[0].components[1].shape {
        MaskShape::LuminanceRange { lo, hi, .. } => (*lo, *hi),
        s => panic!("{s:?}"),
    };
    let before = range(&h);
    // (away from the radial's pin, which is at the middle)
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.2}, {"kind": "up", "x": 0.2, "y": 0.2}]));
    assert_ne!(range(&h), before, "a click on the photo picked the tones");
    // the same for a luminance component chosen in the list
    h.app.ui.tool.clear();
    exec(&mut h, "mask.editComponent", json!({"component": 1}));
    assert!(masking::lum_picking(&h.app), "its row arms the picker: tool {:?}", h.app.ui.tool);
}

// #145: a press on another mask's pin puts away every gradient, outline and range tool (the old list had five of them)
#[test]
fn a_pin_press_puts_every_gradient_and_range_tool_away() {
    for tool in ["linear", "radial", "path", "lasso", "colorRange", "lumRange", "luminanceRange", "depthRange"] {
        assert!(masking::pin_press_puts_away(tool), "{tool}");
    }
    // the Brush and Object tools keep their own rules there; nothing else is a tool to put away
    for tool in ["brush", "object", "maskPointColor", "wbPicker", ""] {
        assert!(!masking::pin_press_puts_away(tool), "{tool:?}");
    }
    for k in KINDS.iter().filter(|k| !matches!(k.id, "brush" | "object")) {
        assert!(k.tool.is_none_or(masking::pin_press_puts_away), "{}", k.id);
    }
}
