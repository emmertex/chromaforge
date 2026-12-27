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
    masking_panel_of(compact, 1000.0)
}

/// [`masking_panel`] in a window `height` points tall (a tall one keeps every section on show).
fn masking_panel_of(compact: bool, height: f32) -> Headless {
    let mut a = app();
    a.ui.settings.compact_layout = compact;
    let mut h = Headless::new(a, [1200.0, height], 1.0);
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
    // tall enough for the second mask's track to clear the footer whether or not the AI Models button is shown above
    // the list (it is in a build with the AI mask models, such as a workspace build)
    let mut h = masking_panel_of(false, 1400.0);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange", "lo": 0.2, "hi": 0.8}));
    let (first, second) = (develop(&h).masks[0].id, develop(&h).masks[1].id);
    exec(&mut h, "mask.select", json!({"id": first}));
    h.step();
    // open the other mask's branch (only the selected mask's opens by itself)
    let r = h.request("ui.clickWidget", json!({"id": format!("maskCollapse:{second}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let track = widget(&h, "lumRange:0").expect("the other mask's range track is on show");
    // a press under the footer goes to the footer, not the track: the track must lie wholly above it
    let panel = h.app.right_panel_rect.expect("the right panel was drawn");
    let footer = crate::panels::right::footer_rect(panel, crate::panels::right::SYNC_BAR_H);
    assert!(track.bottom() <= footer.top(), "the track (bottom {}) lies above the footer (top {})", track.bottom(), footer.top());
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

// ------------------------------------------------------------------------------------------------ section headers, sliders (#138 #82 #146 #66 #48 #49 #51 #204)

fn clicked(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
}

// #138: a click on a section's title opens just that one while Solo Mode is on, in the new look as in Classic
#[test]
fn a_section_title_clicked_in_solo_mode_folds_the_others_in_both_layouts() {
    for compact in [false, true] {
        let mut h = masking_panel_of(compact, 3200.0);
        exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
        h.step();
        // fold Detail (a click on an open section), then turn Solo Mode on and open it again
        clicked(&mut h, "section:mask:detail");
        assert!(h.app.ui.section_folded("mask:detail"), "compact {compact}: folded");
        exec(&mut h, "mask.solo", json!({"on": true}));
        h.step();
        clicked(&mut h, "section:mask:detail");
        for other in ["light", "color", "effects"] {
            assert!(h.app.ui.section_folded(&format!("mask:{other}")), "compact {compact}: {other} is folded by Solo Mode");
        }
        assert!(!h.app.ui.section_folded("mask:detail"), "compact {compact}: the one clicked is open");
    }
}

// #138: and its context menu turns Solo Mode on and off in the new look too
#[test]
fn the_section_menu_turns_solo_mode_on_in_both_layouts() {
    for compact in [false, true] {
        // (tall: a build with the AI features has more above the sections)
        let mut h = masking_panel_of(compact, 2000.0);
        exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
        h.step();
        assert!(!h.app.ui.mask_solo);
        let r = widget(&h, "section:mask:light").expect("a section title");
        // a secondary click on the title opens its menu
        let at = r.center();
        h.events.push(egui::Event::PointerMoved(at));
        h.events.push(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Secondary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
        h.events.push(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Secondary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
        h.step();
        assert!(widget(&h, "maskSectionMenu:solo").is_some(), "compact {compact}: the menu has its Solo Mode item");
        clicked(&mut h, "maskSectionMenu:solo");
        assert!(h.app.ui.mask_solo, "compact {compact}: Solo Mode is on");
    }
}

/// The ids the double-click on `label` ran (every frame of the click's own).
fn double_click_label(h: &mut Headless, id: &str) -> Vec<String> {
    let at = widget(h, &format!("sliderLabel:{id}")).unwrap_or_else(|| panic!("{id} has no name on show")).left_center() + egui::vec2(6.0, 0.0);
    let mut ran = Vec::new();
    // (the pointer first leaves the last name it rested on, whose hint would cover this one)
    h.events.push(egui::Event::PointerMoved(egui::pos2(2.0, 2.0)));
    for _ in 0..30 {
        h.step();
    }
    let mut steps = vec![vec![egui::Event::PointerMoved(at)]];
    for pressed in [true, false, true, false] {
        steps.push(vec![egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }]);
    }
    steps.push(vec![]);
    for events in steps {
        h.events.extend(events);
        h.step();
        ran.extend(h.app.frame_log.iter().cloned());
    }
    ran
}

// #82 #146 #66: a double click on a brush slider goes back to the brush preset's value, through `ui.setValue`
#[test]
fn the_brush_sliders_reset_to_the_presets_values_through_ui_set_in_both_layouts() {
    let preset = crate::state::BrushPreset::default();
    for compact in [false, true] {
        let mut h = masking_panel(compact);
        exec(&mut h, "tool.brush", json!({"new": true}));
        h.step();
        for (id, set_to) in [("ui.brushSize", 60.0), ("ui.brushFeather", 10.0), ("ui.brushFlow", 20.0), ("ui.brushDensity", 5.0)] {
            exec(&mut h, "ui.setValue", json!({"id": id, "value": set_to}));
            h.step();
            let ran = double_click_label(&mut h, id);
            let shown = h.app.ui.brush_set(false);
            let want = match id {
                "ui.brushSize" => (shown.size, preset.size),
                "ui.brushFeather" => (shown.feather, preset.feather),
                "ui.brushFlow" => (shown.flow, preset.flow),
                _ => (shown.density, preset.density),
            };
            assert_eq!(want.0, want.1, "compact {compact}: {id} went back to the brush preset's value");
            assert!(ran.iter().any(|r| r == "ui.setValue"), "compact {compact}: {id} was set by the `ui.setValue` command: {ran:?}");
        }
    }
}

// #146: what the panel's interface sliders offer is what the control surfaces' targets do
#[test]
fn the_panels_interface_sliders_are_the_surface_targets() {
    let mut specs: Vec<lcc_develop::ControlSpec> = masking::BRUSH_SLIDERS.iter().map(masking::brush_spec).collect();
    specs.extend([masking::OVERLAY_OPACITY, masking::AUTO_RANGE]);
    for s in specs {
        let t = lcc_surface::targets::target_spec(s.id).unwrap_or_else(|| panic!("{} is a surface target", s.id));
        assert_eq!((s.min, s.max, s.default), (t.min, t.max, t.default), "{}", s.id);
        assert_eq!(t.kind, lcc_surface::targets::TargetKind::Ui, "{}", s.id);
    }
}

// #51 #49 #204: every id a mask slider is drawn with reads its own field, and is in one place of the panel
#[test]
fn every_mask_slider_id_reads_its_field() {
    let mut ids: Vec<&str> = masking::LOCAL.iter().map(|s| s.id).collect();
    ids.extend(masking::TINT.iter().map(|s| s.id));
    ids.extend(masking::GradeZone::ALL.iter().flat_map(|z| z.ids()));
    ids.push("amount");
    // each field set to a value of its own is read back by its id, and by no other id
    let mut j = serde_json::to_value(lcc_develop::LocalAdjustments::default()).expect("settings");
    for (i, id) in ids.iter().enumerate() {
        j[*id] = json!(1.0 + i as f64);
    }
    j["hue_deg"] = json!(true);
    let a: lcc_develop::LocalAdjustments = serde_json::from_value(j).expect("settings");
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(masking::local_get(&a, id), 1.0 + i as f64, "{id}");
    }
    assert_eq!(masking::local_get(&a, "no such slider"), 0.0);
}

#[test]
fn every_mask_slider_is_in_one_section_and_every_section_slider_exists() {
    let local: Vec<&str> = masking::LOCAL.iter().map(|s| s.id).collect();
    let tint: Vec<&str> = masking::TINT.iter().map(|s| s.id).collect();
    let in_groups: Vec<&str> = masking::GROUPS.iter().flat_map(|(_, _, ids)| ids.iter().copied()).collect();
    for id in &local {
        assert_eq!(in_groups.iter().filter(|g| *g == id).count(), 1, "{id} is in exactly one section");
    }
    for id in &in_groups {
        assert!(local.contains(id) || tint.contains(id), "{id} is a slider");
    }
}

#[test]
fn every_grading_zone_slider_is_a_field_the_engine_writes() {
    let mut h = masking_panel(false);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
    let mut n = 0.0;
    for zone in masking::GradeZone::ALL {
        for spec in masking::grade_specs(zone) {
            n += 1.0;
            let v = (spec.min + n).min(spec.max);
            exec(&mut h, "mask.adjust", json!({"values": {spec.id: v}}));
            assert_eq!(masking::local_get(&develop(&h).masks[0].adjust, spec.id), v, "{}: written and read as the same field", spec.id);
        }
    }
}

// ------------------------------------------------------------------------------------------------ failures the panel tells of (#177, the sweep)

fn errors(app: &LccApp) -> Vec<String> {
    app.ui.toasts.iter().filter(|t| t.kind == crate::toast::ToastKind::Error).map(|t| t.text.clone()).collect()
}

/// Runs `f` inside one egui pass.
fn in_pass<R>(ctx: &egui::Context, f: impl FnOnce(&egui::Context) -> R) -> R {
    let mut out = None;
    let mut f = Some(f);
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        if let Some(f) = f.take() {
            out = Some(f(ui.ctx()));
        }
    });
    output.textures_delta.clear();
    out.expect("the pass ran")
}

/// An app with one radial mask on the demo photo.
fn app_with_a_mask() -> (LccApp, lcc_develop::Mask) {
    let mut a = app();
    let id = a.session.visible_cloned()[0];
    a.session.selection = lcc_engine::Selection::single(id);
    a.run("mask.add", json!({"kind": "radial", "center": [0.5, 0.5]})).expect("a mask");
    let m = a.session.develop_of(id).unwrap_or_default().masks[0].clone();
    (a, m)
}

// #177: a rename the engine refuses keeps the field open (what was typed is not lost) and says why, once
#[test]
fn a_rename_that_fails_keeps_its_field_open() {
    let (mut a, m) = app_with_a_mask();
    let ctx = egui::Context::default();
    // a mask that is gone (deleted under the open field)
    let gone = lcc_develop::Mask { id: m.id + 100, name: "Old".into(), ..m.clone() };
    assert!(!in_pass(&ctx, |c| masking::commit_mask_rename(&mut a, c, &gone, "New name")), "the engine has no such mask: the field stays");
    assert_eq!(errors(&a).len(), 1, "{:?}", errors(&a));
    // nothing typed, nothing sent: done
    assert!(in_pass(&ctx, |c| masking::commit_mask_rename(&mut a, c, &gone, "  Old ")));
    assert_eq!(errors(&a).len(), 1);
    // a real rename is taken, and ends the field
    assert!(in_pass(&ctx, |c| masking::commit_mask_rename(&mut a, c, &m, "  Sky left ")));
    let id = a.session.active().expect("a photo");
    assert_eq!(a.session.develop_of(id).unwrap_or_default().masks[0].name, "Sky left");
    // a component's rename: the same
    let comp = &m.components[0];
    assert!(!in_pass(&ctx, |c| masking::commit_component_rename(&mut a, c, m.id + 100, 0, comp, "Edge")));
    assert!(in_pass(&ctx, |c| masking::commit_component_rename(&mut a, c, m.id, 0, comp, "Edge")));
    assert_eq!(a.session.develop_of(id).unwrap_or_default().masks[0].components[0].name.as_deref(), Some("Edge"));
}

// #177: the Who picker's update and recompute stop at the first failure, which is told of once
#[test]
fn the_who_picker_stops_at_the_first_failure() {
    let (mut a, m) = app_with_a_mask();
    let photo = a.session.active().expect("a photo");
    let ctx = egui::Context::default();
    a.frame_log.clear();
    let done = in_pass(&ctx, |c| masking::set_who(&mut a, c, photo, m.id + 100, 0, &[], None));
    assert!(!done);
    assert_eq!(errors(&a).len(), 1, "{:?}", errors(&a));
    assert!(a.frame_log.iter().any(|c| c == "mask.update"), "{:?}", a.frame_log);
    assert!(!a.frame_log.iter().any(|c| c == "masks.recompute"), "the recompute is not run after a failed update: {:?}", a.frame_log);
}

// #67: the overlay options menu's rows are the table's, each shows the key its command has now, and each does its command
#[test]
fn the_overlay_menu_shows_the_keymap_and_each_row_flips_its_switch() {
    let mut h = masking_panel(false);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
    h.step();
    let mac = false;
    // the keys: the keymap's, rebound ones included; Show Pins has the one key nobody can rebind
    assert_eq!(masking::menu_key(&h.app, mac, "view.maskUnselectedPins", None).as_deref(), Some("Alt+V"));
    assert_eq!(masking::menu_key(&h.app, mac, "view.maskPins", Some("V")).as_deref(), Some("V"));
    let r = h.app.run("app.setShortcut", json!({"id": "view.maskUnselectedPins", "shortcut": "Shift+K"})).expect("a rebinding");
    assert_eq!(r["shortcut"], "Shift+K", "{r}");
    assert_eq!(masking::menu_key(&h.app, mac, "view.maskUnselectedPins", None).as_deref(), Some("Shift+K"), "a rebound key shows as rebound");
    assert!(masking::overlay_all_tip(&h.app, mac).contains("Ctrl+Shift+O"), "{}", masking::overlay_all_tip(&h.app, mac));
    // the rows
    clicked(&mut h, "button:maskOverlayMenu");
    h.step();
    for id in ["menuitem:maskOverlayAuto", "menuitem:maskUnselectedPins", "menuitem:maskPins", "menuitem:maskOverlayAll"] {
        assert!(widget(&h, id).is_some(), "{id} is in the menu");
    }
    let (unselected, auto) = (h.app.ui.mask_unselected_pins, h.app.ui.mask_overlay_auto);
    clicked(&mut h, "menuitem:maskUnselectedPins");
    assert_ne!(h.app.ui.mask_unselected_pins, unselected, "the row flipped its switch");
    clicked(&mut h, "button:maskOverlayMenu");
    h.step();
    clicked(&mut h, "menuitem:maskOverlayAuto");
    assert_ne!(h.app.ui.mask_overlay_auto, auto);
}

// #83: a component's sign and its word are the same operation, for every operation (the new look's row read the word back
// from the icon with a catch-all)
#[test]
fn a_components_sign_and_word_agree_for_every_operation() {
    use lcc_develop::MaskOp;
    for (op, sign, word) in
        [(MaskOp::Add, Icon::Plus, "Add"), (MaskOp::Subtract, Icon::Minus, "Subtract"), (MaskOp::Intersect, Icon::Intersect, "Intersect")]
    {
        assert_eq!(masking::component_op_sign(1, op), Some(sign));
        assert_eq!(masking::component_op_word(1, op), Some(word));
        // the first component starts the mask: neither
        assert_eq!((masking::component_op_sign(0, op), masking::component_op_word(0, op)), (None, None));
    }
}

// ------------------------------------------------------------------------------------------------ starting an AI mask (B3b-1: #77 #78 #79 #185)

/// A photo with `n` radial masks, and the context to start things from.
fn photo_with_masks(n: usize) -> (LccApp, lcc_catalog::PhotoId, egui::Context) {
    let mut a = app();
    let id = a.session.visible_cloned()[0];
    a.session.selection = lcc_engine::Selection::single(id);
    for _ in 0..n {
        a.run("mask.add", json!({"kind": "radial", "center": [0.5, 0.5]})).expect("a mask");
    }
    (a, id, egui::Context::default())
}

fn masks_of(a: &LccApp, id: lcc_catalog::PhotoId) -> Vec<lcc_develop::Mask> {
    a.session.develop_of(id).unwrap_or_default().masks.clone()
}

// #77: one function makes a mask or a component of a kind for every start (Object, Describe, the tiles and menus); one test per op
#[test]
fn a_new_mask_or_a_component_of_each_operation_is_made_by_one_function() {
    use lcc_develop::MaskOp;
    let (mut a, id, _) = photo_with_masks(0);
    // `new`: a mask of its own
    masking::add_component(&mut a, "sky", "new", json!({})).expect("a new mask");
    let masks = masks_of(&a, id);
    assert_eq!((masks.len(), masks[0].components.len()), (1, 1));
    assert!(matches!(masks[0].components[0].shape, MaskShape::Sky));
    // each operation: a component of the selected mask, by that operation
    for (op, expected) in [("add", MaskOp::Add), ("subtract", MaskOp::Subtract), ("intersect", MaskOp::Intersect)] {
        let before = masks_of(&a, id)[0].components.len();
        masking::add_component(&mut a, "subject", op, json!({})).unwrap_or_else(|e| panic!("{op}: {e:?}"));
        let masks = masks_of(&a, id);
        assert_eq!(masks.len(), 1, "{op} made no second mask");
        let added = masks[0].components.get(before).unwrap_or_else(|| panic!("{op} added a component"));
        assert_eq!(added.op, expected, "{op}");
        assert!(matches!(added.shape, MaskShape::Subject), "{op}");
    }
    // the shape's own parameters go with it, and a refusal comes back as the engine's error
    masking::add_component(&mut a, "radial", "add", json!({"center": [0.25, 0.75]})).expect("a radial");
    assert!(
        matches!(masks_of(&a, id)[0].components.last().map(|c| &c.shape), Some(MaskShape::Radial { center, .. }) if (center.x - 0.25).abs() < 1e-9)
    );
    assert!(masking::add_component(&mut a, "sky", "sideways", json!({})).is_err(), "an operation the engine does not know");
    a.run("mask.select", json!({"id": null})).expect("nothing selected");
    assert!(masking::add_component(&mut a, "sky", "add", json!({})).is_err(), "no mask to add to");
}

// #78: a component added after the model download is the one edited, the Object tool is on, and the hint is shown
// (begin_ai used to leave the index on whatever it was and put no hint up)
#[test]
fn an_object_part_started_after_the_download_is_the_one_edited() {
    use lcc_develop::SegMask;
    let (mut a, id, ctx) = photo_with_masks(1);
    a.ui.active_mask_component = None;
    a.ui.tool.clear();
    // the stored selection stands in for the model's work: the part is added without it
    let seg = serde_json::to_value(SegMask::from_logits(16, &vec![8.0f32; 16 * 16])).expect("a selection");
    let reply = in_pass(&ctx, |c| masking::begin_object(&mut a, c, "add", json!({"seg": seg}))).expect("an Object part");
    assert!(reply.is_object() || reply.is_null(), "{reply}");
    let parts = &masks_of(&a, id)[0].components;
    assert_eq!(parts.len(), 2);
    assert!(matches!(parts[1].shape, MaskShape::Object { .. }));
    assert_eq!(a.ui.active_mask_component, Some(1), "the new part is the one edited");
    assert_eq!(a.ui.tool, "object", "its clicks come next");
    assert!(a.ui.toasts.iter().any(|t| t.text == crate::i18n::tr("Click the object to select it · ⌥-click leaves a part out")), "the hint is up");
    // a refusal is the engine's, and changes none of it
    a.ui.tool.clear();
    a.ui.active_mask_component = Some(0);
    assert!(in_pass(&ctx, |c| masking::begin_object(&mut a, c, "sideways", json!({"seg": seg}))).is_err());
    assert_eq!((a.ui.tool.as_str(), a.ui.active_mask_component), ("", Some(0)));
}

// #79: a new Object mask after the download arms the tool for the first click, as its tile does: no empty mask exists before it
#[test]
fn a_new_object_mask_after_the_download_waits_for_the_first_click() {
    let (mut a, id, _) = photo_with_masks(0);
    masking::begin_ai(&mut a, "object", "new").expect("armed");
    assert!(masks_of(&a, id).is_empty(), "no mask is made before the click");
    assert_eq!(a.ui.mask_new, Some((id.0, "object".into())), "the tool waits for a new mask");
    assert_eq!(a.ui.tool, "object");
    assert_eq!(a.session.active_mask, None);
    assert!(a.ui.toasts.iter().any(|t| t.text == crate::i18n::tr("Click the object to select it · ⌥-click leaves a part out")), "the hint is up");
    // the same arming as the tile's: with a mask selected, it is put away for the new one
    let (mut b, id, ctx) = photo_with_masks(1);
    in_pass(&ctx, |c| masking::start_new(&mut b, c, "object"));
    assert_eq!((b.ui.mask_new.clone(), b.ui.tool.clone(), masks_of(&b, id).len()), (Some((id.0, "object".into())), "object".into(), 1));
}

// #185: begin_ai knows the two AI kinds and four operations, and refuses the rest instead of opening a Describe field
#[test]
fn begin_ai_refuses_what_is_not_an_ai_mask() {
    let (mut a, id, _) = photo_with_masks(0);
    for kind in ["brush", "sky", "", "Object", "prompt "] {
        assert!(masking::begin_ai(&mut a, kind, "new").is_err(), "{kind:?} is not an AI mask");
        assert_eq!(a.ui.describe, None, "{kind:?} opened no Describe field");
    }
    for op in ["", "ADD", "replace"] {
        assert!(masking::begin_ai(&mut a, "prompt", op).is_err(), "{op:?} is not an operation");
        assert_eq!(a.ui.describe, None);
        assert!(masking::begin_ai(&mut a, "object", op).is_err());
    }
    assert!(masks_of(&a, id).is_empty() && a.ui.mask_new.is_none() && a.ui.tool.is_empty(), "nothing was started");
    // Describe: the field opens for the operation
    for op in ["new", "add", "subtract", "intersect"] {
        masking::begin_ai(&mut a, "prompt", op).expect("the field opens");
        assert_eq!(a.ui.describe, Some((op.to_string(), String::new())));
    }
}

// ------------------------------------------------------------------------------------------------ the Roles window (B3b-2: #69-#71 #178-#182)

use crate::panels::masking::{RoleBinding, RoleScope, Roles};

/// The scope as the engine stores it, in the window's words: an exhaustive match, so a new kind of scope in the engine is a
/// compile error here, not a role the window shows as unknown.
fn window_scope(s: &lcc_engine::people_store::Scope) -> RoleScope {
    use lcc_engine::people_store::Scope;
    match s {
        Scope::Folder(f) => RoleScope::Folder(f.clone()),
        Scope::Album(a) => RoleScope::Album(*a),
        Scope::Dates { from, to } => RoleScope::Dates { from: from.clone(), to: to.clone() },
        Scope::Photos(ids) => RoleScope::Photos(ids.clone()),
    }
}

// #69 #180: the window reads what the engine really says of each kind of scope, and the Clear it builds from that reading
// clears exactly that binding (before, dates and photos were rewritten by hand, and anything else was "Everywhere")
#[test]
fn every_kind_of_scope_the_engine_stores_is_read_and_cleared_as_itself() {
    let (mut a, id, _) = photo_with_masks(0);
    let given = [
        ("Bride", json!({"folder": "/shoot/church"})),
        ("Groom", json!({"album": 3})),
        ("Best man", json!({"from": "2026-05-01", "to": "2026-05-03"})),
        ("Officiant", json!({"ids": [id.0, 7]})),
    ];
    for (role, scope) in &given {
        a.run("people.setRole", json!({"role": role, "person": "Sam", "scope": scope})).unwrap_or_else(|e| panic!("{role}: {e}"));
    }
    let told = a.run("people.roles", json!({})).expect("the roles");
    let roles = masking::parse_roles(&told).expect("readable");
    assert_eq!((roles.all.len(), roles.unreadable), (4, 0), "{told}");
    let stored: Vec<RoleScope> = a.session.people_store().roles.iter().map(|b| window_scope(&b.scope)).collect();
    let read: Vec<RoleScope> = roles.all.iter().map(|b| b.scope.clone()).collect();
    assert_eq!(read, stored, "what the window reads is what the engine holds");
    assert!(matches!(read[0], RoleScope::Folder(_)) && matches!(read[1], RoleScope::Album(3)));
    assert!(matches!(&read[2], RoleScope::Dates { from, to } if (from.as_str(), to.as_str()) == ("2026-05-01", "2026-05-03")));
    assert_eq!(read[3], RoleScope::Photos(vec![id.0, 7]));
    // each Clear takes out its own binding and no other
    for (i, b) in roles.all.iter().enumerate() {
        let scope = b.scope.clear_scope().unwrap_or_else(|| panic!("{:?} can be cleared", b.scope));
        let r = a.run("people.clearRole", json!({"role": b.role, "scope": scope})).expect("a clear");
        assert_eq!(r["removed"], 1, "{:?}", b.scope);
        assert_eq!(a.session.people_store().roles.len(), roles.all.len() - 1 - i);
    }
    // the same role in two scopes: clearing one leaves the other
    a.run("people.setRole", json!({"role": "Bride", "person": "Sam", "scope": {"album": 1}})).expect("a role");
    a.run("people.setRole", json!({"role": "Bride", "person": "Alex", "scope": {"album": 2}})).expect("a role");
    let roles = masking::parse_roles(&a.run("people.roles", json!({})).expect("the roles")).expect("readable");
    let first = roles.all[0].scope.clear_scope().expect("a clear");
    a.run("people.clearRole", json!({"role": "Bride", "scope": first})).expect("a clear");
    assert_eq!(a.session.people_store().roles.len(), 1);
    assert_eq!(a.session.people_store().roles[0].person, "Alex");
}

// #69 #180: a scope the window does not know is shown as unknown (never "Everywhere") and has no Clear; a long or
// multi-byte one is cut on a character boundary
#[test]
fn a_scope_the_window_does_not_know_is_unknown_and_has_no_clear() {
    let long = "é".repeat(400);
    for told in [
        json!({"venue": "church"}),
        json!({}),
        json!(null),
        json!("everywhere"),
        json!({"folder": 3}),
        json!({"photos": [1, "a"]}),
        json!({"folder": "/a", "album": 2}),
        json!({"dates": {"from": "2026-01-01"}}),
        json!({"album": -1}),
        json!({"venue": long}),
    ] {
        let scope = RoleScope::parse(&told);
        assert!(matches!(scope, RoleScope::Other(_)), "{told}: {scope:?}");
        assert_eq!(scope.words(), "Unknown scope", "{told}");
        assert_ne!(scope.words(), "Everywhere");
        assert_eq!(scope.clear_scope(), None, "{told}: nothing to clear by");
        let RoleScope::Other(shown) = &scope else { panic!("other") };
        assert!(shown.chars().count() <= 121, "{} characters", shown.chars().count());
    }
    let RoleScope::Other(cut) = RoleScope::parse(&json!({"venue": "é".repeat(400)})) else { panic!("other") };
    assert!(cut.ends_with('…'), "a cut one says so");
}

// #178 #69: a reply with no list of roles is an error to show; what cannot be read in the list is counted
#[test]
fn a_roles_reply_that_cannot_be_read_is_an_error_and_odd_entries_are_counted() {
    for bad in [json!(null), json!({}), json!({"roles": "none"}), json!({"roles": {"a": 1}}), json!([1, 2]), json!("x")] {
        assert!(masking::parse_roles(&bad).is_err(), "{bad}");
    }
    let r = masking::parse_roles(&json!({
        "here": [{"role": "Bride", "person": "Sam"}, {"role": "x"}, 5],
        "roles": [1, null, {"role": "a"}, {"role": "a", "person": "b"}, {"role": 1, "person": "b", "scope": {}},
                  {"role": "Bride", "person": "Sam", "scope": {"album": 1}}]
    }))
    .expect("a list");
    assert_eq!(r.all.len(), 1);
    assert_eq!(r.unreadable, 5, "every entry that could not be read is counted");
    assert_eq!(r.here, vec![("Bride".to_string(), "Sam".to_string())]);
    // an empty list is empty, not an error
    assert_eq!(masking::parse_roles(&json!({"roles": []})), Ok(Roles::default()));
}

// #182: the engine names a role by its words without regard to case or the spaces around them; so does "applies to this photo"
#[test]
fn a_role_applies_when_the_engine_would_say_so_whatever_the_case() {
    let b = |role: &str, person: &str| RoleBinding { role: role.into(), person: person.into(), scope: RoleScope::Album(1) };
    let here = vec![("bride".to_string(), "SAM".to_string())];
    assert!(masking::role_applies(&here, &b("Bride", "Sam")));
    assert!(masking::role_applies(&here, &b(" Bride ", "sam ")));
    assert!(!masking::role_applies(&here, &b("Bride", "Samuel")));
    assert!(!masking::role_applies(&here, &b("Groom", "Sam")));
    assert!(!masking::role_applies(&[], &b("Bride", "Sam")));
    assert!(!masking::role_applies(&here, &b("", "")));
}

// #181: the folder's whole path, the album's name, an unknown scope as it was told; dates and photos say it all already
#[test]
fn a_scopes_hover_names_what_its_words_cut() {
    let names = |id: u64| (id == 3).then(|| "Wedding".to_string());
    let folder = RoleScope::Folder("/Volumes/Photos/2026/Wedding".into());
    assert_eq!(folder.words(), "Folder Wedding");
    assert_eq!(folder.hover(names).as_deref(), Some("/Volumes/Photos/2026/Wedding"));
    assert_eq!(RoleScope::Album(3).hover(names).as_deref(), Some("Wedding"));
    assert_eq!(RoleScope::Album(4).hover(names), None, "an album that is gone has no name to give");
    assert_eq!(RoleScope::Dates { from: "a".into(), to: "b".into() }.hover(names), None);
    assert_eq!(RoleScope::Photos(vec![1]).hover(names), None);
    assert_eq!(RoleScope::Other("{\"x\":1}".into()).hover(names).as_deref(), Some("{\"x\":1}"));
    // a folder given as a bare name has no parent to cut
    assert_eq!(RoleScope::Folder("/".into()).words(), "Folder /");
}

// #70: what the window read is kept for ROLES_MAX_AGE; another photo, a clock gone back or a stale read asks again
#[test]
fn the_roles_window_reads_again_for_another_photo_or_after_two_seconds() {
    let stale = masking::roles_stale;
    assert!(stale(None, Some(1), 10.0), "nothing read yet");
    assert!(!stale(Some((Some(1), 10.0)), Some(1), 10.0), "just read");
    assert!(!stale(Some((Some(1), 10.0)), Some(1), 11.999), "just under two seconds");
    assert!(stale(Some((Some(1), 10.0)), Some(1), 12.0), "at two seconds");
    assert!(stale(Some((Some(1), 10.0)), Some(1), 12.001), "just over");
    assert!(stale(Some((Some(1), 10.0)), Some(1), 9.999), "the clock went back");
    assert!(stale(Some((Some(1), 10.0)), Some(2), 10.5), "another photo");
    assert!(stale(Some((Some(1), 10.0)), None, 10.5), "no photo now");
    assert!(stale(Some((Some(1), 10.0)), Some(1), f64::NAN), "a clock that is not a number");
    assert!(stale(Some((Some(1), f64::NAN)), Some(1), 10.0));
}

/// The Masking panel with a People mask's Roles window open.
fn roles_window_open() -> Headless {
    let mut h = masking_panel(false);
    // (the window is part of a selected mask's panel)
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
    h.app.ui.roles_window = true;
    h.step();
    h
}

fn set_roles(h: &mut Headless, n: usize) {
    for i in 0..n {
        let r = h.app.run("people.setRole", json!({"role": format!("Role {i}"), "person": "Sam", "scope": {"ids": [i]}}));
        assert!(r.is_ok(), "{r:?}");
    }
}

// #70 #178: a reply that cannot be read is said in the window with its reason, not shown as "No roles yet"
#[test]
fn the_roles_window_says_why_it_cannot_list_the_roles() {
    let mut h = roles_window_open();
    assert!(widget(&h, "roles:empty").is_some(), "no roles: said so");
    assert!(widget(&h, "roles:error").is_none());
    let (ctx, now) = (masking::frame_ctx(&h.app), masking::frame_ctx(&h.app).input(|i| i.time));
    masking::keep_roles(&ctx, h.app.session.active().map(|p| p.0), now, Err("the people file is damaged".into()));
    h.step();
    assert!(widget(&h, "roles:error").is_some(), "the reason is shown");
    assert!(widget(&h, "roles:empty").is_none(), "not as an empty list");
    // a reply that is not a list of roles: the same
    masking::forget_roles(&ctx);
    masking::keep_roles(&ctx, h.app.session.active().map(|p| p.0), now, masking::parse_roles(&json!({"roles": 4})));
    h.step();
    assert!(widget(&h, "roles:error").is_some() && widget(&h, "roles:empty").is_none());
}

// #70: the window asks the engine when it opens and when a role changes, not every frame (people.roles copies the whole
// people file)
#[test]
fn the_roles_window_does_not_ask_the_engine_every_frame() {
    let mut h = roles_window_open();
    set_roles(&mut h, 2);
    masking::forget_roles(&masking::frame_ctx(&h.app));
    h.step();
    h.step();
    h.step();
    assert!(!h.app.frame_log.iter().any(|c| c == "people.roles"), "a frame with nothing changed asked again: {:?}", h.app.frame_log);
    // a Clear is shown at the next frame
    assert_eq!(widgets(&h, "button:roleClear:").len(), 2);
    clicked(&mut h, "button:roleClear:0");
    h.step();
    assert_eq!(widgets(&h, "button:roleClear:").len(), 1, "the cleared role is gone from the list");
}

// #71 #179: past 500 roles the window says how many there are; clearing some brings the rest into the list
#[test]
fn the_roles_window_says_when_it_shows_only_the_first_500() {
    let mut h = roles_window_open();
    set_roles(&mut h, masking::ROLES_SHOWN + 1);
    masking::forget_roles(&masking::frame_ctx(&h.app));
    h.step();
    assert_eq!(widgets(&h, "button:roleClear:").len(), masking::ROLES_SHOWN, "the first 500 are listed");
    assert!(widget(&h, "roles:more").is_some(), "and the rest are said to be there");
    clicked(&mut h, "button:roleClear:0");
    h.step();
    assert_eq!(widgets(&h, "button:roleClear:").len(), masking::ROLES_SHOWN, "the 501st took its place");
    assert!(widget(&h, "roles:more").is_none(), "nothing is hidden now");
    // exactly 500: nothing hidden
    assert_eq!(h.app.session.people_store().roles.len(), masking::ROLES_SHOWN);
}

// ------------------------------------------------------------------------------------------------ the mixer and Point Color tables (B3b-3: #61 #142 #183)

// #61 #142: the mask Color Mixer's ids are the engine's bands by the tabs' groups, and what a slider reads is what mask.mixer wrote
// for that band and group (24 of them: the old hand-typed table and its `_ => hue` could drift from either)
#[test]
fn the_mask_color_mixers_ids_and_values_are_the_bands_by_group() {
    let groups: Vec<&str> = crate::panels::edit::MIXER_GROUPS[..3].iter().map(|(_, k)| *k).collect();
    assert_eq!(groups, ["hue", "sat", "lum"]);
    let ids = masking::mask_mixer_ids();
    let mut all = std::collections::BTreeSet::new();
    for (row, group) in ids.iter().zip(&groups) {
        for (id, band) in row.iter().zip(lcc_develop::MIXER_BANDS) {
            assert_eq!(*id, format!("maskMixer.{band}.{group}"));
            assert!(lcc_develop::controls::find(&format!("mixer.{band}.{group}")).is_some(), "the photo's slider {band}.{group} the mask's copies");
            assert!(all.insert(*id), "{id} twice");
        }
    }
    assert_eq!(all.len(), 24);
    // the engine writes `<band>.<group>` and the panel reads the same band and group back
    let mut h = masking_panel(false);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
    let mut n = 0.0;
    for band in lcc_develop::MIXER_BANDS {
        for group in &groups {
            n += 1.0;
            exec(&mut h, "mask.mixer", json!({"values": {format!("{band}.{group}"): n}}));
        }
    }
    let mixer = develop(&h).masks[0].mixer;
    let mut n = 0.0;
    for hsl in mixer.bands() {
        for group in &groups {
            n += 1.0;
            assert_eq!(masking::mixer_value(&hsl, group), Some(n), "{group}");
        }
    }
    // a key that is no group reads nothing (it used to read Hue)
    for odd in ["", "all", "Hue", "hue "] {
        assert_eq!(masking::mixer_value(&lcc_develop::Hsl { hue: 5.0, sat: 6.0, lum: 7.0 }, odd), None, "{odd:?}");
    }
}

// #61 #142 #183: every local Point Color slider is a field of a sample, written by the key mask.pointColorSet takes and read by
// the row's own getter (the old `match key { _ => lum_range }` read any misspelt key as the last field)
#[test]
fn every_local_point_color_slider_reads_what_the_command_wrote() {
    let mut h = masking_panel(false);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
    let r = exec(&mut h, "mask.pointColorPick", json!({"x": 0.5, "y": 0.5}));
    assert_eq!(r["index"], 0, "{r}");
    assert_eq!(masking::MASK_POINT_FIELDS.len(), 11);
    let (mut keys, mut fields) = (std::collections::BTreeSet::new(), std::collections::BTreeSet::new());
    for (i, row) in masking::MASK_POINT_FIELDS.iter().enumerate() {
        assert_eq!(row.id, format!("maskPointColor.{}", row.field));
        assert!(
            lcc_develop::controls::find(&format!("pointColor.0.{}", row.field)).is_some(),
            "{}: the photo has a control of this field",
            row.field
        );
        assert!(keys.insert(row.key) && fields.insert(row.field), "{} twice", row.field);
        // a different number for each field, in range for all of them
        exec(&mut h, "mask.pointColorSet", json!({"index": 0, "values": {row.key: 3.0 + 7.0 * i as f64}}));
    }
    let pc = develop(&h).masks[0].point_colors[0];
    for (i, row) in masking::MASK_POINT_FIELDS.iter().enumerate() {
        assert_eq!((row.get)(&pc), 3.0 + 7.0 * i as f64, "{}", row.key);
    }
}

// ------------------------------------------------------------------------------------------------ the rest (B3b-4: #56 #57 #58 #62 #63 #64 #144 #147 #186 #86 #87)

/// A click on the widget `id`, with every command the frames of it ran.
fn click_logging(h: &mut Headless, id: &str) -> Vec<String> {
    let pos = widget(h, id).unwrap_or_else(|| panic!("{id} is on show")).center();
    let mut ran = Vec::new();
    h.events.push(egui::Event::PointerMoved(pos));
    h.step();
    ran.extend(h.app.frame_log.iter().cloned());
    for pressed in [true, false] {
        h.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        h.step();
        ran.extend(h.app.frame_log.iter().cloned());
    }
    h.step();
    ran.extend(h.app.frame_log.iter().cloned());
    ran
}

/// A double click on the widget `id` (the pointer first leaves what it rested on, so no earlier hint covers the row).
fn double_click_row(h: &mut Headless, id: &str) {
    let pos = widget(h, id).unwrap_or_else(|| panic!("{id} is on show")).center();
    h.events.push(egui::Event::PointerMoved(egui::pos2(2.0, 2.0)));
    for _ in 0..30 {
        h.step();
    }
    h.events.push(egui::Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false, true, false] {
        h.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        h.step();
    }
    h.step();
}

fn key(h: &mut Headless, key: &str) {
    let r = h.request("ui.key", json!({"key": key}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

fn type_text(h: &mut Headless, text: &str) {
    let r = h.request("ui.text", json!({"text": text}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

fn focused_field(h: &Headless) -> Option<egui::Id> {
    masking::frame_ctx(&h.app).memory(|m| m.focused())
}

// #58 #56: a part with no name starts its rename with an empty field (its label is the hint): Return with nothing typed leaves it
// unnamed (it used to be given its own label as a name), and what is typed is its name; both layouts, the text field of the kit
#[test]
fn renaming_a_part_that_has_no_name_keeps_it_unnamed_until_something_is_typed() {
    for compact in [false, true] {
        let mut h = masking_panel(compact);
        exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
        h.step();
        let mask = develop(&h).masks[0].id;
        let undo = h.app.session.undo.len();
        double_click_row(&mut h, "component:0");
        assert_eq!(h.app.ui.renaming_component, Some((mask, 0, String::new())), "compact={compact}: no name, nothing in the field");
        assert!(widget(&h, "componentRename:0").is_some(), "compact={compact}: the field is on show");
        assert_eq!(focused_field(&h), Some(crate::text_field::id("componentRename:0")), "compact={compact}: and has the keyboard");
        key(&mut h, "Return");
        assert_eq!(h.app.ui.renaming_component, None, "compact={compact}: Return ends it");
        assert_eq!(develop(&h).masks[0].components[0].name, None, "compact={compact}: nothing typed, no name");
        assert_eq!(h.app.session.undo.len(), undo, "compact={compact}: and no step in History");
        // typed: it is the name, and the field then starts with it
        double_click_row(&mut h, "component:0");
        type_text(&mut h, "Edge");
        key(&mut h, "Return");
        assert_eq!(develop(&h).masks[0].components[0].name.as_deref(), Some("Edge"), "compact={compact}");
        double_click_row(&mut h, "component:0");
        assert_eq!(h.app.ui.renaming_component, Some((mask, 0, "Edge".to_string())));
        let undo = h.app.session.undo.len();
        key(&mut h, "Return");
        assert_eq!(h.app.session.undo.len(), undo, "compact={compact}: the same name again is no change");
        // Escape leaves the name as it was
        double_click_row(&mut h, "component:0");
        type_text(&mut h, "More");
        key(&mut h, "Escape");
        assert_eq!(develop(&h).masks[0].components[0].name.as_deref(), Some("Edge"), "compact={compact}: Escape cancels");
        assert_eq!(h.app.ui.renaming_component, None);
    }
}

// #56: the mask's rename field and the Describe field are the kit's text fields: registered, focused when they open, typed into
#[test]
fn the_mask_rename_and_describe_fields_take_the_keyboard_as_the_kits_text_fields() {
    for compact in [false, true] {
        let mut h = masking_panel(compact);
        exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
        let mask = develop(&h).masks[0].clone();
        h.app.ui.renaming_mask = Some((mask.id, mask.name.clone()));
        h.step();
        h.step();
        assert!(widget(&h, &format!("maskRename:{}", mask.id)).is_some(), "compact={compact}: registered");
        assert_eq!(focused_field(&h), Some(crate::text_field::id(&format!("maskRename:{}", mask.id))), "compact={compact}");
        // (what is in the field is selected: typing replaces it)
        type_text(&mut h, "Sky left");
        key(&mut h, "Return");
        assert_eq!(develop(&h).masks[0].name, "Sky left", "compact={compact}");
        assert_eq!(h.app.ui.renaming_mask, None);
        // Describe, under the selected mask
        masking::open_describe(&mut h.app, "add");
        h.step();
        h.step();
        assert!(widget(&h, "maskDescribe").is_some(), "compact={compact}: registered");
        assert_eq!(focused_field(&h), Some(crate::text_field::id("maskDescribe")), "compact={compact}");
        type_text(&mut h, "the boat");
        assert_eq!(h.app.ui.describe, Some(("add".to_string(), "the boat".to_string())), "compact={compact}");
        key(&mut h, "Escape");
        assert_eq!(h.app.ui.describe, None, "compact={compact}");
    }
}

// #86: a Describe field opened on one photo is closed by another photo coming up (it asks for what to select on the photo it was opened on)
#[test]
fn a_describe_field_closes_when_another_photo_comes_up() {
    let mut h = masking_panel(false);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
    let photos = h.app.session.visible_cloned();
    assert!(photos.len() >= 2, "the demo has more than one photo");
    masking::open_describe(&mut h.app, "add");
    h.step();
    h.step();
    assert!(h.app.ui.describe.is_some(), "it stays while the photo does");
    exec(&mut h, "library.select", json!({"ids": [photos[1].0]}));
    h.step();
    assert_ne!(h.app.session.active(), Some(photos[0]));
    assert_eq!(h.app.ui.describe, None, "another photo: closed");
    // opened on the second photo, it stays there
    masking::open_describe(&mut h.app, "new");
    h.step();
    h.step();
    assert!(h.app.ui.describe.is_some());
    // a field opened without the panel's own function (a script's) belongs to the photo it is first seen on
    h.app.ui.describe = None;
    h.step();
    h.app.ui.describe = Some(("new".into(), String::new()));
    h.step();
    exec(&mut h, "library.select", json!({"ids": [photos[0].0]}));
    h.step();
    assert_eq!(h.app.ui.describe, None);
}

// #62: another mask starts at its first Point Color sample, the same one keeps the sample being edited
#[test]
fn the_point_color_sample_being_edited_starts_again_with_another_mask() {
    let mut h = masking_panel(false);
    for _ in 0..2 {
        exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
        for _ in 0..2 {
            exec(&mut h, "mask.pointColorPick", json!({"x": 0.5, "y": 0.5}));
        }
    }
    let (a, b) = (develop(&h).masks[0].id, develop(&h).masks[1].id);
    exec(&mut h, "mask.select", json!({"id": a}));
    h.step();
    h.app.ui.mask_point_color = 1;
    h.step();
    h.step();
    assert_eq!(h.app.ui.mask_point_color, 1, "the same mask keeps its sample");
    exec(&mut h, "mask.select", json!({"id": b}));
    h.step();
    assert_eq!(h.app.ui.mask_point_color, 0, "another mask starts at its first");
    h.app.ui.mask_point_color = 1;
    exec(&mut h, "mask.select", json!({"id": null}));
    h.step();
    assert_eq!(h.app.ui.mask_point_color, 0, "and none selected: the first again");
}

// #63: the heading over Amount names the mask as the list does: a mask from before automatic names shows what it selects
#[test]
fn the_amount_heading_names_a_mask_as_the_list_does() {
    let (a, id, _) = photo_with_masks(1);
    // (a mask from before automatic names)
    let m = lcc_develop::Mask { name: "Mask 3".into(), ..masks_of(&a, id)[0].clone() };
    assert!(lcc_develop::recipe::generic_name(&m.name));
    let title = masking::mask_title(&m);
    assert_eq!(title, "Radial Gradient", "the list shows what it selects");
    assert_ne!(title, m.name);
    assert_eq!(masking::amount_heading(&m, 0), title, "so does the heading");
    // a name of its own is the name
    let named = lcc_develop::Mask { name: "Sky left".into(), ..m.clone() };
    assert_eq!(masking::amount_heading(&named, 0), "Sky left");
    // nothing to name it by: Mask N (counted from 1)
    let blank = lcc_develop::Mask { name: "  ".into(), components: Vec::new(), ..m };
    assert_eq!(masking::amount_heading(&blank, 2), "Mask 3");
    assert_eq!(masking::amount_heading(&blank, usize::MAX), format!("Mask {}", usize::MAX), "an index at the end of its range does not wrap");
}

// #64: why an AI mask is badged: no click picked yet, or not computed for this photo; and what the badge says and does for each
#[test]
fn an_ai_masks_badge_says_what_is_missing_and_a_click_only_updates_what_can_be() {
    use lcc_develop::{Mask, MaskComponent, MaskOp};
    let part = |shape: MaskShape| Mask {
        components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape }],
        ..Default::default()
    };
    let object = |hint: Vec<lcc_geom::Point>| MaskShape::Object { hint, exclude: Vec::new(), seg: None, detail: Vec::new(), edge: 0.0 };
    assert_eq!(masking::mask_ai_status(&part(object(Vec::new()))), Some(masking::AiStatus::PickObject));
    assert_eq!(masking::mask_ai_status(&part(object(vec![lcc_geom::Point::new(0.5, 0.5)]))), Some(masking::AiStatus::Stale));
    assert_eq!(
        masking::mask_ai_status(&part(MaskShape::Prompt { text: "sky".into(), seg: None, detail: Vec::new(), edge: 0.0 })),
        Some(masking::AiStatus::Stale)
    );
    assert_eq!(
        masking::mask_ai_status(&part(MaskShape::Radial { center: Default::default(), rx: 0.1, ry: 0.1, angle: 0.0, feather: 50.0, invert: false })),
        None
    );
    assert!(masking::AiStatus::Stale.updates() && !masking::AiStatus::PickObject.updates());
    assert!(masking::AiStatus::Stale.tip().contains(crate::i18n::tr("Click to update it.")));
    assert!(!masking::AiStatus::PickObject.tip().contains(crate::i18n::tr("Click to update it.")), "nothing to click to update");
    assert_ne!(masking::AiStatus::Stale.words(), masking::AiStatus::PickObject.words());
}

// #57: the badge of a stale AI mask is one drawing in both layouts: it shows, a click on it asks for an update (an Object with no
// click picked has none to ask for), and the click is not the row's
#[test]
fn a_stale_ai_badge_does_the_same_in_both_layouts() {
    use lcc_develop::{Mask, MaskComponent, MaskOp};
    for compact in [false, true] {
        let mut h = masking_panel(compact);
        let photo = h.app.session.active().expect("a photo");
        let mut d = develop(&h);
        let part = |shape: MaskShape| vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape }];
        d.masks.push(Mask {
            id: 5,
            components: part(MaskShape::Prompt { text: "the sky".into(), seg: None, detail: Vec::new(), edge: 0.0 }),
            ..Default::default()
        });
        d.masks.push(Mask {
            id: 6,
            components: part(MaskShape::Object { hint: Vec::new(), exclude: Vec::new(), seg: None, detail: Vec::new(), edge: 0.0 }),
            ..Default::default()
        });
        h.app.session.set_develop(photo, d, "paste").expect("masks");
        exec(&mut h, "mask.select", json!({"id": 5}));
        h.step();
        assert!(widget(&h, "maskStale:5").is_some() && widget(&h, "maskStale:6").is_some(), "compact={compact}: both badges show");
        // the stale mask: a click asks for the update, and does not select the other row
        exec(&mut h, "mask.select", json!({"id": 6}));
        h.step();
        let ran = click_logging(&mut h, "maskStale:5");
        assert!(ran.iter().any(|c| c == "mask.updateAi"), "compact={compact}: the update was asked for: {ran:?}");
        assert_eq!(h.app.session.active_mask, Some(6), "compact={compact}: the click was the badge's, not the row's");
        // the Object with no click: only the hover says so, nothing is asked of the engine
        let ran = click_logging(&mut h, "maskStale:6");
        assert!(!ran.iter().any(|c| c == "mask.updateAi"), "compact={compact}: {ran:?}");
    }
}

// #144: Smoothness is a hundredth of the engine's falloff, which runs 0..1: a falloff of 0.8 reads 80 (it read 100 and its drag wrote
// at most 0.5), and nothing is written until the slider moves
#[test]
fn the_smoothness_slider_covers_the_engines_whole_falloff_range() {
    assert_eq!(masking::smoothness_of(0.8), 80.0);
    assert_eq!((masking::smoothness_of(0.0), masking::smoothness_of(1.0)), (0.0, 100.0));
    assert_eq!((masking::smoothness_of(1.5), masking::smoothness_of(-0.2)), (100.0, 0.0), "out of range is held to the ends");
    assert_eq!(masking::smoothness_of(f64::NAN), 10.0, "a number that is not one reads as the default");
    assert_eq!(masking::feather_of(80.0), 0.8);
    assert_eq!((masking::feather_of(0.0), masking::feather_of(100.0), masking::feather_of(150.0), masking::feather_of(-5.0)), (0.0, 1.0, 1.0, 0.0));
    assert_eq!(masking::feather_of(f64::INFINITY), 0.1);
    assert_eq!(masking::feather_of(masking::smoothness_of(0.1)), 0.1, "the engine's default falloff is the slider's default");
    for kind in ["luminanceRange", "depthRange"] {
        let mut h = masking_panel_of(false, 1400.0);
        // (a depth range needs the depth model: put one in the document as a script's paste does)
        let photo = h.app.session.active().expect("a photo");
        let mut d = develop(&h);
        let shape: MaskShape = match kind {
            "luminanceRange" => MaskShape::LuminanceRange { lo: 0.2, hi: 0.8, lo_feather: 0.8, hi_feather: 0.8 },
            _ => MaskShape::DepthRange { lo: 0.2, hi: 0.8, feather: 0.8 },
        };
        d.masks.push(lcc_develop::Mask {
            id: 1,
            components: vec![lcc_develop::MaskComponent { anchor: None, name: None, op: lcc_develop::MaskOp::Add, invert: false, shape }],
            ..Default::default()
        });
        h.app.session.set_develop(photo, d, "paste").expect("a mask");
        exec(&mut h, "mask.select", json!({"id": 1}));
        h.step();
        h.step();
        let undo = h.app.session.undo.len();
        let track = widget(&h, "slider:smoothness").unwrap_or_else(|| panic!("{kind}: the Smoothness slider shows"));
        assert_eq!(h.app.session.undo.len(), undo, "{kind}: reading it writes nothing");
        // a short drag from where 80 is: the new value is near it, not at most 50
        let from = egui::pos2(track.left() + 0.8 * track.width(), track.center().y);
        h.events.push(egui::Event::PointerMoved(from));
        h.step();
        h.events.push(egui::Event::PointerButton {
            pos: from,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
        for dx in [-3.0, -6.0, -9.0] {
            h.events.push(egui::Event::PointerMoved(from + egui::vec2(dx, 0.0)));
            h.step();
        }
        h.events.push(egui::Event::PointerButton {
            pos: from + egui::vec2(-9.0, 0.0),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
        h.step();
        let written = match develop(&h).masks[0].components[0].shape {
            MaskShape::LuminanceRange { lo_feather, hi_feather, lo, hi } => {
                assert_eq!((lo, hi), (0.2, 0.8), "{kind}: the range itself is where it was");
                assert_eq!(lo_feather, hi_feather, "{kind}: both falloffs at once");
                lo_feather
            }
            MaskShape::DepthRange { feather, lo, hi } => {
                assert_eq!((lo, hi), (0.2, 0.8), "{kind}: the range itself is where it was");
                feather
            }
            ref other => panic!("{kind}: {other:?}"),
        };
        assert!(written > 0.6 && written < 0.8, "{kind}: a little under 0.8, not held to 0.5: {written}");
    }
}

// #147 #186: a mask id that is given and is not a mask id is an error, as the engine's commands refuse it (a string and -1 meant
// the selected mask, 2^32 + 1 meant mask 1)
#[test]
fn edit_component_refuses_an_id_that_is_not_a_mask_id_as_the_engine_does() {
    let mut h = masking_panel(false);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
    exec(&mut h, "mask.add", json!({"kind": "linear"}));
    let first = develop(&h).masks[0].id;
    assert_eq!(first, 1);
    let second = develop(&h).masks[1].id;
    assert_eq!(h.app.session.active_mask, Some(second));
    let odd = [
        json!("1"),
        json!(-1),
        json!(4_294_967_297u64),
        json!(1.5),
        json!(true),
        json!([]),
        json!({}),
        json!(18_446_744_073_709_551_615u64),
        json!(1e30),
    ];
    for id in &odd {
        let ours = h.app.run("mask.editComponent", json!({"id": id, "component": 0}));
        let theirs = h.app.run("mask.mixer", json!({"id": id, "reset": true}));
        assert!(ours.is_err(), "{id}: the panel's command took it ({ours:?})");
        assert!(theirs.is_err(), "{id}: and the engine's command refuses it too ({theirs:?})");
        assert_eq!(h.app.session.active_mask, Some(second), "{id}: nothing was selected by it");
    }
    // absent or null: the selected mask; a real id: that mask
    assert!(h.app.run("mask.editComponent", json!({"component": 0})).is_ok());
    assert!(h.app.run("mask.editComponent", json!({"id": null, "component": 0})).is_ok());
    assert_eq!(h.app.session.active_mask, Some(second));
    assert!(h.app.run("mask.editComponent", json!({"id": first, "component": 0})).is_ok());
    assert_eq!(h.app.session.active_mask, Some(first));
    // a mask that is not there is still an error of its own
    assert!(h.app.run("mask.editComponent", json!({"id": 77, "component": 0})).is_err());
    // the helper alone
    assert_eq!(masking::mask_id_param(&json!({}), "c"), Ok(None));
    assert_eq!(masking::mask_id_param(&json!({"id": 4_294_967_295u64}), "c"), Ok(Some(u32::MAX)));
    assert!(masking::mask_id_param(&json!({"id": 4_294_967_296u64}), "c").is_err(), "one past the largest id");
}

// #87: "Reset settings on new mask": the engine's value is the owner; the saved copy follows it, and a saved choice reaches it once
#[test]
fn the_saved_reset_on_new_mask_follows_the_engine_after_the_first_frame() {
    let mut h = masking_panel(false);
    assert!(!h.app.session.mask_reset_new);
    exec(&mut h, "mask.next", json!({"resetNew": true}));
    h.step();
    assert!(h.app.ui.mask_reset_new, "the saved copy follows the engine");
    // a later write to the saved copy is not the owner's: the engine's value stands, the copy goes back to it
    h.app.ui.mask_reset_new = false;
    h.step();
    assert!(h.app.session.mask_reset_new && h.app.ui.mask_reset_new);
    exec(&mut h, "mask.next", json!({"resetNew": false}));
    h.step();
    assert!(!h.app.session.mask_reset_new && !h.app.ui.mask_reset_new);
}

// ================================================================================================ B5: the tests the review found missing

/// Where the screen shows the text `label` (the centre of its first painting).
fn text_at(h: &Headless, label: &str) -> Option<egui::Pos2> {
    h.view.painted_shapes().iter().find_map(|s| match s {
        egui::epaint::Shape::Text(t) if t.galley.job.text == label => Some(t.pos + t.galley.rect.center().to_vec2()),
        _ => None,
    })
}

/// Every text on show that starts with `prefix`.
fn texts_starting(h: &Headless, prefix: &str) -> Vec<String> {
    h.view.painted_text().into_iter().filter(|t| t.starts_with(prefix)).collect()
}

/// A primary click at `pos`, with every command the frames of it ran.
fn click_at_logging(h: &mut Headless, pos: egui::Pos2) -> Vec<String> {
    let mut ran = Vec::new();
    h.events.push(egui::Event::PointerMoved(pos));
    h.step();
    ran.extend(h.app.frame_log.iter().cloned());
    for pressed in [true, false] {
        h.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        h.step();
        ran.extend(h.app.frame_log.iter().cloned());
    }
    h.step();
    ran.extend(h.app.frame_log.iter().cloned());
    ran
}

/// Closes the menu that is open (Escape with none open leaves the photo for the grid: call it only with one open).
fn close_menu(h: &mut Headless) {
    key(h, "Escape");
    h.step();
    h.step();
}

/// Opens the context menu of the widget `id` (a right click on it; none may be open).
fn open_menu_of(h: &mut Headless, id: &str) {
    let at = widget(h, id).unwrap_or_else(|| panic!("{id} is on show")).center();
    let r = h.request("ui.click", json!({"x": at.x, "y": at.y, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

/// Whether the item `label` of the context menu of `row` runs `command` when it is clicked (a disabled item runs nothing).
fn menu_item_runs(h: &mut Headless, row: &str, label: &str, command: &str) -> bool {
    open_menu_of(h, row);
    let at = text_at(h, label).unwrap_or_else(|| panic!("`{label}` is in the menu of {row}"));
    let ran = click_at_logging(h, at);
    // (the menu closes on the click, an item that is off included; Escape only if it is still there)
    if text_at(h, label).is_some() {
        close_menu(h);
    }
    ran.iter().any(|c| c == command)
}

// #201 (T05): Move Up and Move Down are offered where there is somewhere to move to, in both looks
#[test]
fn a_masks_move_up_and_down_are_offered_only_where_the_mask_can_move() {
    for compact in [false, true] {
        let mut h = masking_panel(compact);
        for _ in 0..3 {
            exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
        }
        h.step();
        // (each check reads the order again: an item that runs moves its mask)
        for (position, up, down) in [(0, false, true), (1, true, true), (2, true, false)] {
            let id = develop(&h).masks[position].id;
            let row = format!("mask:{id}");
            assert_eq!(menu_item_runs(&mut h, &row, "Move Up", "mask.move"), up, "compact={compact}: Move Up of mask {position} of 3");
            let id = develop(&h).masks[position].id;
            let row = format!("mask:{id}");
            assert_eq!(menu_item_runs(&mut h, &row, "Move Down", "mask.move"), down, "compact={compact}: Move Down of mask {position} of 3");
        }
        // the only mask has nowhere to go
        let mut h = masking_panel(compact);
        exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
        h.step();
        let row = format!("mask:{}", develop(&h).masks[0].id);
        assert!(!menu_item_runs(&mut h, &row, "Move Up", "mask.move"), "compact={compact}: one mask, Move Up");
        assert!(!menu_item_runs(&mut h, &row, "Move Down", "mask.move"), "compact={compact}: one mask, Move Down");
    }
}

// #201 (T05): a part's menu has Mode (and it works) from the second part on, and says Delete takes the mask with it for the only one
#[test]
fn a_parts_menu_offers_mode_after_the_first_and_names_what_delete_takes() {
    use lcc_develop::MaskOp;
    for compact in [false, true] {
        let mut h = masking_panel(compact);
        exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
        h.step();
        // one part: no Mode; Delete takes the mask
        open_menu_of(&mut h, "component:0");
        assert!(text_at(&h, "Mode").is_none(), "compact={compact}: the first part has no Mode");
        let delete = texts_starting(&h, "Delete \"");
        assert_eq!(delete.len(), 1, "compact={compact}: {delete:?}");
        assert!(delete[0].ends_with("(and the mask)"), "compact={compact}: the only part: {}", delete[0]);
        close_menu(&mut h);
        // two parts: Delete takes the part only
        exec(&mut h, "mask.addComponent", json!({"kind": "linear", "op": "add"}));
        h.step();
        open_menu_of(&mut h, "component:1");
        let delete = texts_starting(&h, "Delete \"");
        assert_eq!(delete.len(), 1, "compact={compact}: {delete:?}");
        assert!(!delete[0].contains("(and the mask)"), "compact={compact}: one of two parts: {}", delete[0]);
        close_menu(&mut h);
        open_menu_of(&mut h, "component:0");
        assert!(text_at(&h, "Mode").is_none(), "compact={compact}: the first of two still has no Mode");
        close_menu(&mut h);
        // the second part: Mode is there, and its Intersect combines the part so
        open_menu_of(&mut h, "component:1");
        let mode = text_at(&h, "Mode").unwrap_or_else(|| panic!("compact={compact}: the second part has Mode"));
        click_at_logging(&mut h, mode);
        h.step();
        let intersect = text_at(&h, "Intersect").unwrap_or_else(|| panic!("compact={compact}: Mode lists Intersect"));
        click_at_logging(&mut h, intersect);
        assert_eq!(develop(&h).masks[0].components[1].op, MaskOp::Intersect, "compact={compact}");
        assert_eq!(develop(&h).masks[0].components[0].op, MaskOp::Add, "compact={compact}: the first part is left alone");
    }
}

/// A photo with `masks` radial masks, and the first of them with `parts` parts in all (a tall window keeps them on show).
fn crowded_panel(compact: bool, masks: usize, parts: usize) -> Headless {
    let mut h = masking_panel_of(compact, 3000.0);
    for _ in 0..masks {
        h.app.run("mask.add", json!({"kind": "radial", "center": [0.5, 0.5]})).expect("a mask under the cap");
    }
    let first = develop(&h).masks[0].id;
    h.app.run("mask.select", json!({"id": first})).expect("select");
    for _ in 1..parts {
        h.app.run("mask.addComponent", json!({"kind": "radial", "op": "add", "center": [0.5, 0.5]})).expect("a part under the cap");
    }
    h.settle(Duration::from_secs(60));
    h
}

// #202 (T06): at the cap a click on a tile, and Duplicate in a mask's menu, say the engine's refusal and change nothing
#[test]
fn at_the_cap_a_new_mask_and_a_duplicate_say_the_engine_refused_and_the_list_is_as_it_was() {
    let cap = lcc_develop::MAX_MASKS;
    for compact in [false, true] {
        let mut h = crowded_panel(compact, cap, 1);
        let order = |h: &Headless| develop(h).masks.iter().map(|m| m.id).collect::<Vec<_>>();
        let before = order(&h);
        assert_eq!(before.len(), cap);
        // the tile: a Sky is made by the click (a Radial arms its tool and waits for the photo), which the engine refuses
        let refusal = h.app.run("mask.add", json!({"kind": "sky"})).expect_err("the cap refuses a new mask");
        let refusal = crate::state::plain_toast_text(refusal);
        assert!(refusal.contains(&cap.to_string()), "the refusal names the limit: {refusal}");
        h.app.ui.toasts.clear();
        clicked(&mut h, "maskNew:sky");
        assert_eq!(errors(&h.app), std::slice::from_ref(&refusal), "compact={compact}: the tile tells why nothing was made");
        assert_eq!(order(&h), before, "compact={compact}: the list is as it was");
        // the menu's Duplicate (and Duplicate and Invert)
        let first = format!("mask:{}", before[0]);
        for item in ["Duplicate Mask", "Duplicate and Invert Mask"] {
            h.app.ui.toasts.clear();
            assert!(menu_item_runs(&mut h, &first, item, "mask.duplicate"), "compact={compact}: {item} is asked for");
            let told = errors(&h.app);
            assert_eq!(told.len(), 1, "compact={compact}: {item}: {told:?}");
            assert!(told[0].contains(&cap.to_string()), "compact={compact}: {item}: {}", told[0]);
            assert_eq!(order(&h), before, "compact={compact}: {item} made no mask");
        }
        // 100 rows are all laid out
        let rows = (0..cap).filter(|i| widget(&h, &format!("mask:{}", before[*i])).is_some()).count();
        assert_eq!(rows, cap, "compact={compact}: every mask has its row");
    }
}

// #202 (T06): a mask with every part it may hold lists them all inside the panel
#[test]
fn a_mask_with_the_most_parts_it_may_hold_lists_them_inside_the_panel() {
    let parts = lcc_develop::MAX_MASK_COMPONENTS;
    for compact in [false, true] {
        let mut h = crowded_panel(compact, 1, parts);
        assert_eq!(develop(&h).masks[0].components.len(), parts);
        let err = h.app.run("mask.addComponent", json!({"kind": "radial", "op": "add"})).expect_err("one part too many");
        assert!(err.contains(&parts.to_string()), "{err}");
        h.step();
        // (the list scrolls: no row has to be on the screen, none may reach past the panel's sides or lie on the one before)
        let mut above = f32::NEG_INFINITY;
        for i in 0..parts {
            let r = widget(&h, &format!("component:{i}")).unwrap_or_else(|| panic!("compact={compact}: part {i} has its row"));
            assert!(r.left() >= 0.0 && r.right() <= 1200.0, "compact={compact}: part {i} is inside the window's width: {r:?}");
            assert!(r.width() > 100.0 && r.height() > 10.0, "compact={compact}: part {i} has a readable row: {r:?}");
            assert!(r.top() >= above - 0.5, "compact={compact}: part {i} lies below the part before it: {r:?} after {above}");
            above = r.bottom();
        }
        // below the last the rows end (no row drawn past it)
        assert!(widget(&h, &format!("component:{parts}")).is_none());
    }
}

// #203 (T07): see `panels::masking::tests::the_create_new_mask_grid_changes_columns_at_its_limits` (the function is private)

// #206 (T10): the new look's row of a part says its operation in words, none on the first part whatever its operation is
#[test]
fn the_new_looks_part_rows_say_their_operation_and_the_first_part_says_none() {
    use lcc_develop::MaskOp;
    let mut h = masking_panel(true);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
    exec(&mut h, "mask.addComponent", json!({"kind": "linear", "op": "subtract"}));
    exec(&mut h, "mask.addComponent", json!({"kind": "luminanceRange", "op": "intersect"}));
    exec(&mut h, "mask.addComponent", json!({"kind": "linear", "op": "add"}));
    exec(&mut h, "mask.component", json!({"component": 3, "action": "invert"}));
    h.step();
    let comps = develop(&h).masks[0].components.clone();
    assert_eq!(comps.iter().map(|c| c.op).collect::<Vec<_>>(), [MaskOp::Add, MaskOp::Subtract, MaskOp::Intersect, MaskOp::Add]);
    let label = |i: usize| masking::component_label(&comps[i]);
    for (i, expected) in
        [(0, label(0)), (1, format!("Subtract {}", label(1))), (2, format!("Intersect {}", label(2))), (3, format!("Add {} (inverted)", label(3)))]
    {
        assert!(text_at(&h, &expected).is_some(), "part {i} reads `{expected}`: {:?}", h.view.painted_text());
    }
    // the first part has no word before it, even when its own operation is not Add
    let mut d = develop(&h);
    d.masks[0].components[0].op = MaskOp::Subtract;
    let photo = h.app.session.active().expect("a photo");
    h.app.session.set_develop(photo, d, "paste").expect("set");
    h.step();
    h.step();
    assert!(text_at(&h, &label(0)).is_some(), "still `{}` alone", label(0));
    for word in ["Add", "Subtract", "Intersect"] {
        assert!(text_at(&h, &format!("{word} {}", label(0))).is_none(), "no `{word}` before the first part");
    }
    // and in Classic the first part has no sign (the others have)
    assert_eq!((masking::component_op_sign(0, MaskOp::Subtract), masking::component_op_sign(1, MaskOp::Subtract)), (None, Some(Icon::Minus)));
}

// #210 (T14): the tint swatch for any number it may be given: a colour only for a finite hue and strength above zero
#[test]
fn a_tint_swatch_is_a_colour_for_a_hue_and_strength_and_none_for_hostile_numbers() {
    let sw = masking::tint_swatch;
    let red = egui::Color32::from_rgb(255, 0, 0);
    assert_eq!(sw(0.0, 100.0), Some(red));
    // strength: zero and below tint nothing, the least above it does, past 100 is held to 100
    assert_eq!(sw(0.0, 0.0), None);
    assert_eq!(sw(0.0, -1.0), None, "a negative strength");
    assert_eq!(sw(0.0, -1e30), None);
    assert!(sw(0.0, 1e-9).is_some(), "the least strength still tints");
    assert_eq!(sw(0.0, 100.5), Some(red), "past 100 is 100");
    assert_eq!(sw(0.0, 1e30), Some(red));
    // the hue goes round the wheel: a negative one and one past 360 are the colour they are on it
    assert_eq!(sw(360.0, 50.0), sw(0.0, 50.0), "360 is 0");
    assert_eq!(sw(720.0, 50.0), sw(0.0, 50.0));
    assert_eq!(sw(-90.0, 100.0), sw(270.0, 100.0), "-90 is 270");
    assert_eq!(sw(-360.0, 100.0), Some(red));
    assert_ne!(sw(0.0, 100.0), sw(120.0, 100.0), "a hue is a colour");
    assert_eq!(sw(120.0, 100.0), Some(egui::Color32::from_rgb(0, 255, 0)));
    // numbers that are no numbers: nothing to draw (and no panic)
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(sw(bad, 100.0), None, "hue {bad}");
        assert_eq!(sw(0.0, bad), None, "strength {bad}");
    }
}

// #211 (T15): the mask Hue slider runs the same distance each way, Lightroom's reach unless Expanded sliders is on, and
// what the engine keeps is the wider range either way (the narrow one only limits the slider)
#[test]
fn the_mask_hue_slider_is_symmetric_and_the_standard_reach_is_lightrooms_34_degrees() {
    let hue = masking::LOCAL.iter().find(|s| s.id == "hue").expect("the Hue slider");
    assert!((lcc_develop::LOCAL_HUE_STANDARD - 34.377).abs() < 1e-3, "{}", lcc_develop::LOCAL_HUE_STANDARD);
    assert_eq!(lcc_develop::LOCAL_HUE_MAX, 180.0);
    for (expanded, reach) in [(false, lcc_develop::LOCAL_HUE_STANDARD), (true, lcc_develop::LOCAL_HUE_MAX)] {
        let s = masking::local_spec(hue, expanded);
        assert_eq!((s.min, s.max), (-reach, reach), "expanded={expanded}: the same either way");
        assert!(s.min < s.default && s.default < s.max, "expanded={expanded}: the default is inside");
    }
    // another slider keeps its range with the setting on or off, and the id is matched exactly
    for s in masking::LOCAL.iter().filter(|s| s.id != "hue") {
        for expanded in [false, true] {
            let n = masking::local_spec(s, expanded);
            assert_eq!((n.min, n.max), (s.min, s.max), "{} expanded={expanded}", s.id);
        }
    }
    // what is stored: the standard reach, a little past it and the wide end are kept; past the wide end is held to it
    let kept = |v: f64| {
        let mut j = serde_json::to_value(lcc_develop::LocalAdjustments::default()).expect("settings");
        j["hue"] = json!(v);
        j["hue_deg"] = json!(true);
        let a: lcc_develop::LocalAdjustments = serde_json::from_value(j).expect("settings");
        a.clamped().hue
    };
    let (standard, wide) = (lcc_develop::LOCAL_HUE_STANDARD, lcc_develop::LOCAL_HUE_MAX);
    assert_eq!(kept(standard), standard);
    assert_eq!(kept(standard + 0.01), standard + 0.01, "past the slider's narrow end is still kept");
    assert_eq!(kept(-standard - 0.01), -standard - 0.01);
    assert_eq!(kept(wide), wide);
    assert_eq!(kept(-wide), -wide);
    assert_eq!(kept(wide + 0.01), wide, "past the wide end is held to it");
    assert_eq!(kept(-wide - 0.01), -wide);
}

// #197 (T01): the issue 694 sequence (tests_masking.rs) in both layouts: the parts under their mask, the bin only on hover, the
// plus and minus on the mask's row, a part's bin and menu, the fold, and the badge of a stale AI mask
#[test]
fn the_issue_694_sequence_runs_the_same_in_both_layouts() {
    use lcc_develop::{Mask, MaskComponent, MaskOp};
    for compact in [false, true] {
        let tag = format!("compact={compact}");
        let mut h = masking_panel(compact);
        let has = |h: &Headless, id: &str| widget(h, id).is_some();
        exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.2, "ry": 0.2}));
        exec(&mut h, "mask.addComponent", json!({"kind": "linear", "op": "add", "start": [0.3, 0.3], "end": [0.7, 0.7]}));
        exec(&mut h, "tool.brush", json!({"op": "subtract"}));
        h.settle(Duration::from_secs(60));
        assert_eq!(develop(&h).masks[0].components.len(), 3, "{tag}");
        let mask = develop(&h).masks[0].id;
        let row = format!("mask:{mask}");
        // the mask's bin shows only while the pointer is on its row
        h.events.push(egui::Event::PointerMoved(egui::pos2(2.0, 2.0)));
        for _ in 0..3 {
            h.step();
        }
        assert!(!has(&h, &format!("maskDeleteRow:{mask}")), "{tag}: no bin without the pointer on the row");
        let r = h.request("ui.hoverWidget", json!({"id": row}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        assert!(has(&h, &format!("maskDeleteRow:{mask}")) && has(&h, "button:maskDelete"), "{tag}: the bin shows on hover");
        // plus and minus are on the row, the parts under it, each with its bin and menu
        assert!(has(&h, &format!("button:maskPlus:{mask}")) && has(&h, &format!("button:maskMinus:{mask}")), "{tag}: plus and minus");
        for i in 0..3 {
            for id in [format!("component:{i}"), format!("button:componentDelete:{i}"), format!("button:componentMenu:{i}")] {
                assert!(has(&h, &id), "{tag}: {id}");
            }
        }
        // a part's row picks it and its tool
        clicked(&mut h, "component:1");
        assert_eq!((h.app.ui.active_mask_component, h.app.ui.tool.as_str()), (Some(1), "linear"), "{tag}");
        clicked(&mut h, "component:2");
        assert_eq!((h.app.ui.active_mask_component, h.app.ui.tool.as_str()), (Some(2), "brush"), "{tag}");
        // a part's menu opens from its dots
        clicked(&mut h, "button:componentMenu:0");
        h.step();
        assert!(!texts_starting(&h, "Duplicate \"").is_empty(), "{tag}: the part's menu is open: {:?}", h.view.painted_text());
        close_menu(&mut h);
        // a part's bin takes that part out
        clicked(&mut h, "button:componentDelete:1");
        assert_eq!(develop(&h).masks[0].components.len(), 2, "{tag}");
        // the fold hides the parts and shows them again
        assert!(!h.app.ui.is_mask_collapsed(mask), "{tag}");
        clicked(&mut h, &format!("button:maskCollapse:{mask}"));
        h.step();
        assert!(h.app.ui.is_mask_collapsed(mask) && !has(&h, "component:0"), "{tag}: folded");
        clicked(&mut h, &format!("button:maskCollapse:{mask}"));
        h.step();
        assert!(!h.app.ui.is_mask_collapsed(mask) && has(&h, "component:0"), "{tag}: open again");
        // an AI mask that has to be computed again wears its badge, and the mask above it does not
        let photo = h.app.session.active().expect("a photo");
        let mut d = develop(&h);
        d.masks.push(Mask {
            id: 9,
            components: vec![MaskComponent {
                anchor: None,
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Prompt { text: "the sky".into(), seg: None, detail: Vec::new(), edge: 0.0 },
            }],
            ..Default::default()
        });
        h.app.session.set_develop(photo, d, "paste").expect("a stale mask");
        h.step();
        h.step();
        assert!(has(&h, "maskStale:9") && !has(&h, &format!("maskStale:{mask}")), "{tag}: the badge is on the stale mask only");
        // the mask's bin takes the mask out
        let r = h.request("ui.hoverWidget", json!({"id": row}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        clicked(&mut h, "button:maskDelete");
        assert!(develop(&h).masks.iter().all(|m| m.id != mask), "{tag}: the mask is gone");
    }
}

#[test]
fn a_gesture_on_the_part_of_a_track_under_the_footer_is_refused() {
    let mut h = masking_panel_of(false, 1400.0);
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange", "lo": 0.2, "hi": 0.8}));
    h.step();
    let track = widget(&h, "lumRange:0").expect("the range track");
    let footer_top = |h: &Headless| {
        let panel = h.app.right_panel_rect.expect("the right panel was drawn");
        crate::panels::right::footer_rect(panel, crate::panels::right::SYNC_BAR_H).top()
    };
    // a window short enough for the footer to begin 6 pt below the top of the track
    let height = 1400.0 - (footer_top(&h) - (track.top() + 6.0));
    let mut h = masking_panel_of(false, height);
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange", "lo": 0.2, "hi": 0.8}));
    h.step();
    let track = widget(&h, "lumRange:0").expect("the range track");
    assert!(track.top() < footer_top(&h) && track.bottom() > footer_top(&h) + 6.0, "the footer cuts the track: {track}");
    for method in ["ui.clickWidget", "ui.dragWidget", "ui.hoverWidget"] {
        let r = h.request(method, json!({"id": "lumRange:0", "fx": 0.2, "fy": 0.95, "dx": 60.0}), T);
        assert_eq!(r["ok"], false, "{method}: {r}");
        let error = r["error"].as_str().unwrap_or_default();
        assert!(error.contains("`lumRange:0` is hidden") && error.contains("ui.scroll"), "{method}: {r}");
        assert!(h.app.synthetic.is_empty(), "{method}: nothing is queued");
    }
    // the part on show still takes the drag
    let r = h.request("ui.dragWidget", json!({"id": "lumRange:0", "fx": 0.2, "fy": 0.1, "dx": 60.0, "steps": 4}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    let MaskShape::LuminanceRange { lo, .. } = develop(&h).masks[0].components[0].shape else { panic!("a luminance mask") };
    assert!(lo > 0.2, "the drag moved the low end: {lo}");
}
