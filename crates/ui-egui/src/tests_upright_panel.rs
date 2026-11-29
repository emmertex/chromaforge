//! Headless tests of Upright's controls in the Transform section (issue #1274): the Guided Upright
//! tool has its own icon, the redundant "Upright" heading is gone and the active mode is named
//! instead, and switching modes never moves the mode buttons (what read as "Upright" flashing).
//! Issue #1684: the tool armed there draws over the Edit panel at once, and the six modes sit in a
//! grid with one even gap.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::RightPanel;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn rect(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// Develop with Upright's controls on screen: the Crop panel's Geometry, or (Classic) the Edit
/// panel's Transform section.
fn transform() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.open_sections = vec!["geometry".to_string()];
    h.settle(SETTLE);
    if rect(&h, "button:upright-off").is_none() {
        let r = h.request("engine.execute", json!({"command": "panel.crop"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
    }
    assert!(rect(&h, "button:upright-off").is_some(), "Upright's modes are on screen");
    h
}

fn upright(h: &Headless) -> lcc_develop::Upright {
    let id = h.app.session.active().expect("a photo");
    h.app.session.catalog.photo(id).expect("the photo").develop.geometry.upright
}

fn click(h: &mut Headless, id: &str) {
    let c = rect(h, id).unwrap_or_else(|| panic!("{id} is on screen")).center();
    h.time += 1.0;
    let r = h.request("ui.click", json!({"x": c.x, "y": c.y}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

#[test]
fn guided_icon_turns_guided_upright_on_and_the_mode_is_named() {
    let mut h = transform();
    assert!(rect(&h, "label:upright").is_none(), "no separate Upright heading");
    assert!(rect(&h, "label:uprightMode").is_some(), "the mode in use is named");
    assert!(rect(&h, "icon:uprightGuidedTool").is_some(), "Guided Upright has its icon");
    click(&mut h, "icon:uprightGuidedTool");
    assert_eq!(upright(&h), lcc_develop::Upright::Guided, "the icon switches Upright to Guided");
    assert_eq!(h.app.ui.tool, "guidedUpright", "ready to draw guides");
    click(&mut h, "icon:uprightGuidedTool");
    assert!(h.app.ui.tool.is_empty(), "a second click puts the tool down");
    assert_eq!(upright(&h), lcc_develop::Upright::Guided, "and keeps the mode");
}

#[test]
fn switching_modes_never_moves_the_mode_buttons() {
    let mut h = transform();
    let before = rect(&h, "button:upright-full").expect("Full");
    for mode in ["upright-level", "upright-off", "upright-guided", "upright-off"] {
        click(&mut h, &format!("button:{mode}"));
        let now = rect(&h, "button:upright-full").expect("Full");
        assert!((now.top() - before.top()).abs() < 0.5, "after {mode} the modes moved: {before:?} → {now:?}");
    }
}

/// Develop with the Edit panel's Transform section open and in view (a tall window: the section sits
/// under the closed ones): the panel the Guided Upright tool is armed from (issue #1684).
fn transform_section() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1280.0, 1900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.right = RightPanel::Edit;
    h.app.ui.open_sections = vec!["geometry".to_string()];
    h.settle(SETTLE);
    assert!(rect(&h, "icon:uprightGuidedTool").is_some(), "Transform's Upright row is on screen");
    h
}

fn guides_len(h: &Headless) -> usize {
    let id = h.app.session.active().expect("a photo");
    h.app.session.catalog.photo(id).expect("the photo").develop.geometry.guides.len()
}

/// A drag on the photo from `(x0, y0)` to `(x1, y1)`, each a share of the way across it.
fn drag_photo(h: &mut Headless, from: (f64, f64), to: (f64, f64)) {
    let ((x0, y0), (x1, y1)) = (from, to);
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": x0, "y": y0}, {"kind": "drag", "x": x1, "y": y1}, {"kind": "up", "x": x1, "y": y1}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

/// The tool's path from the Transform section, for each of the two controls that arm it: the
/// guides draw over the Edit panel at once (no Crop & Straighten first), Delete removes the selected
/// guide and never asks about the photo, and Esc puts the tool down, leaving Transform where it is.
fn guides_draw_from_the_transform_section(h: &mut Headless, arm: &str) {
    let id = h.app.session.active().expect("a photo");
    let before = guides_len(h);
    click(h, arm);
    assert_eq!(upright(h), lcc_develop::Upright::Guided, "{arm} switches Upright to Guided");
    assert_eq!(h.app.ui.tool, "guidedUpright", "{arm} arms the tool");
    assert_eq!(h.app.ui.right, RightPanel::Edit, "over the Edit panel: no Crop & Straighten needed");

    // a drag along what should be a horizontal line draws a guide, and it is on screen
    drag_photo(h, (0.3, 0.3), (0.7, 0.3));
    assert_eq!(guides_len(h), before + 1, "the drag on the photo drew a guide");
    let guide = rect(h, "uprightGuide:0").unwrap_or_else(|| panic!("the guide is drawn over the photo"));
    assert_eq!(h.app.ui.right, RightPanel::Edit, "and the Transform section stays up");

    // a click on the guide selects it; Delete removes that guide alone: no dialog, the photo stays
    h.time += 1.0;
    let r = h.request("ui.click", json!({"x": guide.center().x, "y": guide.center().y}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.selected_guide, Some((id.0, 0)), "the guide is selected");
    let r = h.request("ui.key", json!({"key": "Delete"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(guides_len(h), before, "Delete removed the selected guide");
    assert!(h.app.ui.dialog.is_none(), "and asked nothing about deleting the photo");
    assert!(h.app.session.active().is_some(), "the photo is still there");

    // Esc puts the tool down where it stands; a drag on the photo is the loupe's again
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.tool.is_empty(), "Esc puts the tool down");
    assert_eq!(h.app.ui.right, RightPanel::Edit, "leaving the Transform section up");
    drag_photo(h, (0.3, 0.6), (0.7, 0.6));
    assert_eq!(guides_len(h), before, "with the tool down, a drag draws nothing");
}

/// Issue #1684: the Guided icon and the Guided mode arm the tool where they are, and the guides
/// draw over the Edit panel; Done and a double-click on the photo put it down as in the Crop panel.
#[test]
fn the_guided_icon_and_the_guided_mode_draw_guides_over_the_transform_section() {
    let mut h = transform_section();
    assert!(h.app.ui.tool.is_empty(), "nothing is armed to begin with");
    guides_draw_from_the_transform_section(&mut h, "icon:uprightGuidedTool");
    guides_draw_from_the_transform_section(&mut h, "button:upright-guided");

    // Done (Return) puts the tool down too, without leaving the Transform section
    click(&mut h, "icon:uprightGuidedTool");
    assert_eq!(h.app.ui.tool, "guidedUpright");
    let r = h.request("engine.execute", json!({"command": "tool.done"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.tool.is_empty(), "Done puts the tool down");
    assert_eq!(h.app.ui.right, RightPanel::Edit, "without leaving the Transform section");
    assert_eq!(upright(&h), lcc_develop::Upright::Guided, "and keeps the mode");

    // a double-click on the photo finishes the tool (issue #297), over the Edit panel too
    click(&mut h, "button:upright-guided");
    assert_eq!(h.app.ui.tool, "guidedUpright");
    // (not a triple-click with the click on the mode before)
    h.time += 1.0;
    let click = json!({"kind": "down", "x": 0.5, "y": 0.5});
    let up = json!({"kind": "up", "x": 0.5, "y": 0.5});
    let r = h.request("ui.pointer", json!({"events": [click, up, click, up]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.tool.is_empty(), "the double-click puts the tool down");
    assert_eq!(h.app.ui.right, RightPanel::Edit, "and stays over the Edit panel");
}

/// A tool armed in the Transform section ends when that section is folded: nothing stays armed
/// over the photo that the user cannot see or click.
#[test]
fn folding_transform_puts_an_armed_guided_tool_down() {
    let mut h = transform_section();
    click(&mut h, "button:upright-guided");
    assert_eq!(h.app.ui.tool, "guidedUpright");
    let r = h.request("engine.execute", json!({"command": "section.geometry"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(rect(&h, "icon:uprightGuidedTool").is_none(), "the section is folded");
    drag_photo(&mut h, (0.3, 0.5), (0.7, 0.5));
    assert!(h.app.ui.tool.is_empty(), "the tool went down with its section");
    assert_eq!(guides_len(&h), 0, "and the drag drew nothing");
}

/// Shift+T's route works beside it: the tool command opens Crop & Straighten with the tool up.
#[test]
fn the_tool_command_still_opens_crop_and_straighten() {
    let mut h = transform_section();
    let r = h.request("engine.execute", json!({"command": "tool.guidedUpright"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.right, RightPanel::Crop);
    assert_eq!(h.app.ui.tool, "guidedUpright");
}

/// The six modes are a grid with one even gap: as much between two columns as between the two rows
/// (issue #1684; the rows used to touch while the columns were 4 apart), and the columns share the
/// width.
#[test]
fn the_mode_grid_has_one_even_gap() {
    let h = transform_section();
    let g = |k: &str| rect(&h, &format!("button:upright-{k}")).unwrap_or_else(|| panic!("{k} is on screen"));
    let (off, auto, guided, level, vertical, full) = (g("off"), g("auto"), g("guided"), g("level"), g("vertical"), g("full"));
    let even = |a: f32, b: f32, what: &str| assert!((a - b).abs() < 0.5, "{what}: {a} vs {b}");
    let (col, row) = (auto.left() - off.right(), level.top() - off.bottom());
    even(col, row, "the gap between columns and the gap between the rows");
    even(guided.left() - auto.right(), col, "the first and second gaps between columns");
    even(vertical.top() - auto.bottom(), row, "the gap under each column");
    even(level.top(), vertical.top(), "the second row's top");
    for (a, b) in [(&off, &auto), (&auto, &guided), (&level, &vertical), (&vertical, &full)] {
        even(a.width(), b.width(), "the columns share the width");
    }
    even(off.height(), level.height(), "the rows are one height");
}

/// The Modern layout's Optics ▸ Transform card arms the tool the same way, and putting the card
/// away puts the tool down with it.
#[test]
fn the_modern_transform_card_draws_guides_too() {
    let mut h = transform_section();
    for (method, params) in [
        ("engine.execute", json!({"command": "view.modernLayout", "params": {"on": true}})),
        ("ui.clickWidget", json!({"id": "modern:group:optics"})),
        ("ui.clickWidget", json!({"id": "modern:more:geometry"})),
    ] {
        let r = h.request(method, params, T);
        assert_eq!(r["ok"], true, "{method}: {r}");
        h.settle(SETTLE);
    }
    click(&mut h, "icon:uprightGuidedTool");
    assert_eq!(h.app.ui.tool, "guidedUpright");
    drag_photo(&mut h, (0.3, 0.3), (0.7, 0.3));
    assert_eq!(guides_len(&h), 1, "the drag over the Modern layout drew a guide");

    // back to the group's sliders: the card with the tool's icon is gone, and the tool with it
    let r = h.request("ui.clickWidget", json!({"id": "modern:moreBack"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(rect(&h, "icon:uprightGuidedTool").is_none(), "the card is gone");
    assert!(h.app.ui.tool.is_empty(), "and the tool went down with it");
}
