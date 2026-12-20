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

// ------------------------------------------------------------------------------------------------ components (#59 #141)

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// A mask of four parts, the third a Luminance Range (the one told apart): radial, linear, luminance, radial.
fn four_part_mask(h: &mut Headless) {
    exec(h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
    exec(h, "mask.addComponent", json!({"kind": "linear", "op": "add"}));
    exec(h, "mask.addComponent", json!({"kind": "luminanceRange", "op": "add"}));
    exec(h, "mask.addComponent", json!({"kind": "radial", "op": "add"}));
    h.step();
}

fn kinds_of(h: &Headless) -> Vec<&'static str> {
    develop(h).masks[0].components.iter().map(|c| masking::kind_of_shape(&c.shape).id).collect()
}

#[test]
fn the_edited_component_follows_what_is_taken_out_or_put_in() {
    // taken out: the one before it takes over, a later one moves up, an earlier one stays
    assert_eq!(masking::index_after_removal(Some(2), 2), Some(1));
    assert_eq!(masking::index_after_removal(Some(0), 0), None, "nothing before the first");
    assert_eq!(masking::index_after_removal(Some(3), 1), Some(2));
    assert_eq!(masking::index_after_removal(Some(1), 3), Some(1));
    assert_eq!(masking::index_after_removal(None, 0), None);
    // put in: at or before it moves it down a place
    assert_eq!(masking::index_after_insertion(Some(1), 1), Some(2));
    assert_eq!(masking::index_after_insertion(Some(2), 1), Some(3));
    assert_eq!(masking::index_after_insertion(Some(0), 1), Some(0));
    assert_eq!(masking::index_after_insertion(None, 0), None);
    assert_eq!(masking::index_after_insertion(Some(usize::MAX), 0), Some(usize::MAX), "never wraps");
}

#[test]
fn deleting_an_earlier_part_keeps_the_edited_part_in_both_layouts() {
    for compact in [false, true] {
        let mut h = masking_panel(compact);
        four_part_mask(&mut h);
        exec(&mut h, "mask.editComponent", json!({"component": 2}));
        h.step();
        let r = h.request("ui.clickWidget", json!({"id": "componentDelete:0"}), T);
        assert_eq!(r["ok"], true, "compact {compact}: {r}");
        h.step();
        assert_eq!(kinds_of(&h), ["linear", "luminanceRange", "radial"], "compact {compact}");
        let edited = h.app.ui.active_mask_component.expect("a part is edited");
        assert_eq!(kinds_of(&h)[edited], "luminanceRange", "compact {compact}: still the Luminance Range, now part {edited}");
    }
}

#[test]
fn the_menu_deletes_a_part_and_the_edited_one_follows() {
    let mut h = masking_panel(false);
    four_part_mask(&mut h);
    exec(&mut h, "mask.editComponent", json!({"component": 3}));
    let ctx = h.view.ctx.clone();
    masking::delete_component(&mut h.app, &ctx, 1, 1);
    assert_eq!(kinds_of(&h), ["radial", "luminanceRange", "radial"]);
    assert_eq!(h.app.ui.active_mask_component, Some(2), "the last part moved up to 2");
    // a refused delete leaves the index alone
    masking::delete_component(&mut h.app, &ctx, 1, 9);
    assert_eq!(h.app.ui.active_mask_component, Some(2));
    assert_eq!(kinds_of(&h).len(), 3);
}

#[test]
fn a_change_from_outside_moves_the_edited_part_with_it() {
    let mut h = masking_panel(false);
    four_part_mask(&mut h);
    exec(&mut h, "mask.editComponent", json!({"component": 3}));
    h.step();
    // a part taken out by a command (or an undo): the index is held to the last one
    exec(&mut h, "mask.component", json!({"component": 3, "action": "delete"}));
    h.step();
    assert_eq!(h.app.ui.active_mask_component, Some(2));
    // a part put in by a command: the newest is the one edited
    exec(&mut h, "mask.component", json!({"component": 0, "action": "duplicate"}));
    h.step();
    assert_eq!(h.app.ui.active_mask_component, Some(3), "{:?}", kinds_of(&h));
    // the edit undone: the count changes back and the index stays inside
    exec(&mut h, "edit.undo", json!({}));
    h.step();
    let n = develop(&h).masks[0].components.len();
    assert!(h.app.ui.active_mask_component.is_some_and(|a| a < n), "{:?} of {n}", h.app.ui.active_mask_component);
}

// ------------------------------------------------------------------------------------------------ range tracks (#60 #72 #74 #75 #76)

#[test]
fn a_range_dragged_in_another_masks_row_changes_that_mask() {
    let mut h = masking_panel(false);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange", "lo": 0.2, "hi": 0.8}));
    let (first, second) = (develop(&h).masks[0].id, develop(&h).masks[1].id);
    exec(&mut h, "mask.select", json!({"id": first}));
    h.step();
    // open the other mask's branch (only the selected mask's opens by itself)
    let r = h.request("ui.clickWidget", json!({"id": format!("maskCollapse:{second}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(widget(&h, "lumRange:0").is_some(), "the other mask's range track is on show");
    let r = h.request("ui.dragWidget", json!({"id": "lumRange:0", "fx": 0.2, "fy": 0.5, "dx": 60.0, "steps": 4}), T);
    assert_eq!(r["ok"], true, "{r}");
    let d = develop(&h);
    assert!(
        matches!(d.masks[0].components[0].shape, MaskShape::Radial { .. }),
        "the selected mask is untouched: {:?}",
        d.masks[0].components[0].shape
    );
    let MaskShape::LuminanceRange { lo, hi, .. } = d.masks[1].components[0].shape else { panic!("{:?}", d.masks[1].components) };
    assert!(lo > 0.2 && hi == 0.8, "the dragged mask's low end moved: {lo}..{hi}");
    assert_eq!(h.app.session.active_mask, Some(first), "and the selection stayed where it was");
}

#[test]
fn a_range_drag_whose_widget_goes_is_closed() {
    let mut h = masking_panel(false);
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange", "lo": 0.2, "hi": 0.8}));
    h.step();
    let at = widget(&h, "lumRange:0").expect("the track").center();
    let down = |h: &mut Headless, pos: egui::Pos2, pressed: bool| {
        h.events.push(egui::Event::PointerMoved(pos));
        h.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        h.step();
    };
    down(&mut h, at, true);
    for dx in [8.0, 16.0, 24.0] {
        h.events.push(egui::Event::PointerMoved(at + egui::vec2(dx, 0.0)));
        h.step();
    }
    assert!(h.app.session.interaction.is_some(), "the drag is open");
    assert_eq!(h.app.ui.dragging_control.as_deref(), Some(masking::RANGE_DRAG));
    // the part is deleted under the drag (a script, an undo): its track is no longer drawn
    exec(&mut h, "mask.component", json!({"component": 0, "action": "delete"}));
    h.step();
    down(&mut h, at + egui::vec2(24.0, 0.0), false);
    for _ in 0..6 {
        h.step();
    }
    assert!(h.app.session.interaction.is_none(), "the History step is closed, not left open for the next edit");
    assert!(h.app.ui.dragging_control.is_none());
}

#[test]
fn the_ends_of_a_range_keep_a_gap_inside_zero_to_one() {
    let g = masking::RANGE_GAP;
    // the end grabbed holds a gap short of the other, at, below and above the gap
    assert_eq!(masking::drag_range(0.2, 0.8, true, 0.5), (0.5, 0.8));
    assert_eq!(masking::drag_range(0.2, 0.8, true, 0.8 - g), (0.8 - g, 0.8));
    assert_eq!(masking::drag_range(0.2, 0.8, true, 0.8 - g / 2.0), (0.8 - g, 0.8));
    assert_eq!(masking::drag_range(0.2, 0.8, true, 0.95), (0.8 - g, 0.8));
    assert_eq!(masking::drag_range(0.2, 0.8, false, 0.2 + g), (0.2, 0.2 + g));
    assert_eq!(masking::drag_range(0.2, 0.8, false, 0.0), (0.2, 0.2 + g));
    // a range at the edge keeps its gap inside 0..1 (it was 0.99..1 closing to nothing, or 1..1)
    assert_eq!(masking::drag_range(0.99, 1.0, false, 0.0), (0.99, 1.0));
    let (lo, hi) = masking::drag_range(1.0, 1.0, false, 0.5);
    assert!((hi - lo - g).abs() < 1e-12 && hi <= 1.0 && lo >= 0.0, "{lo}..{hi}");
    let (lo, hi) = masking::drag_range(0.0, 0.0, true, 0.7);
    assert!((hi - lo - g).abs() < 1e-12 && hi <= 1.0 && lo >= 0.0, "{lo}..{hi}");
    // an end pulled past the photo, a pair the wrong way round, numbers that are not numbers
    assert_eq!(masking::drag_range(0.2, 0.8, true, -5.0), (0.0, 0.8));
    assert_eq!(masking::drag_range(0.2, 0.8, false, 9.0), (0.2, 1.0));
    assert_eq!(masking::drag_range(0.8, 0.2, true, 0.5), (0.5, 0.8));
    for (lo, hi, v) in [(f64::NAN, f64::NAN, f64::NAN), (f64::INFINITY, -f64::INFINITY, 0.5), (1e300, -1e300, f64::MAX)] {
        for low in [true, false] {
            let (a, b) = masking::drag_range(lo, hi, low, v);
            assert!((0.0..=1.0).contains(&a) && (0.0..=1.0).contains(&b) && b - a >= g - 1e-12, "{lo} {hi} {v}: {a}..{b}");
        }
    }
}

// #75: a panel with no width has no track to take a position from: nothing is sent, nothing panics
#[test]
fn a_range_track_in_a_panel_with_no_width_sends_nothing() {
    let mut a = app();
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::theme::apply(&ctx);
    // (the fonts take hold at the start of the next pass)
    let mut warm = ctx.run_ui(crate::headless::HeadlessView::raw_input(egui::vec2(400.0, 400.0), 1.0, 0.0, vec![]), |_| {});
    warm.textures_delta.clear();
    let id = a.session.visible_cloned()[0];
    a.session.selection = lcc_engine::Selection::single(id);
    a.run("mask.add", json!({"kind": "luminanceRange", "lo": 0.2, "hi": 0.8})).expect("a mask");
    let before = a.session.undo.len();
    let shapes =
        [MaskShape::LuminanceRange { lo: 0.2, hi: 0.8, lo_feather: 0.1, hi_feather: 0.1 }, MaskShape::DepthRange { lo: 0.2, hi: 0.8, feather: 0.1 }];
    for width in [0.0_f32, f32::MIN_POSITIVE] {
        for shape in &shapes {
            let mut input = egui::RawInput::default();
            // a press and a drag over where the track would be
            input.events.push(egui::Event::PointerMoved(egui::pos2(5.0, 5.0)));
            input.events.push(egui::Event::PointerButton {
                pos: egui::pos2(5.0, 5.0),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            });
            input.events.push(egui::Event::PointerMoved(egui::pos2(40.0, 5.0)));
            let mut output = ctx.run_ui(input, |ui| {
                ui.allocate_ui(egui::vec2(width, 100.0), |ui| masking::range_controls(&mut a, ui, 1, 0, shape));
            });
            output.textures_delta.clear();
        }
    }
    assert_eq!(a.session.undo.len(), before, "no step was made");
    assert!(a.session.interaction.is_none());
}
