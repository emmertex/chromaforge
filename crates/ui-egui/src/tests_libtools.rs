use std::time::Duration;

use lcc_catalog::PhotoId;
use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn app(view: &str) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": view, "moduleBar": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn center(h: &mut Headless, widget: &str) -> (f64, f64) {
    let w = h.request("ui.widgets", json!({}), T);
    let r = w["result"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["id"] == widget))
        .map(|x| x["rect"].clone())
        .unwrap_or_else(|| panic!("{widget} on screen"));
    (r[0].as_f64().unwrap() + r[2].as_f64().unwrap() / 2.0, r[1].as_f64().unwrap() + r[3].as_f64().unwrap() / 2.0)
}

fn drag(h: &mut Headless, from: (f64, f64), to: (f64, f64)) {
    let r = h.request("ui.drag", json!({"x": from.0, "y": from.1, "toX": to.0, "toY": to.1, "steps": 6}), T);
    assert_eq!(r["ok"], true, "{r}");
}

fn rating(h: &Headless, id: PhotoId) -> u8 {
    h.app.session.catalog.photo(id).unwrap().rating
}

#[test]
fn painter_sprays_and_erases_ratings_by_dragging() {
    let mut h = app("photoGrid");
    let ids = h.app.session.visible_cloned();
    let (a, b) = (ids[0], ids[1]);
    exec(&mut h, "photo.rate", json!({"ids": [a.0, b.0], "rating": 0}));
    let r = exec(&mut h, "tool.painter", json!({"kind": "rating", "value": 4}));
    assert_eq!(r["painter"]["kind"], "rating", "{r}");
    h.settle(SETTLE);
    let sel = h.app.session.selection.clone();
    let (pa, pb) = (center(&mut h, &format!("thumb:{}", a.0)), center(&mut h, &format!("thumb:{}", b.0)));
    drag(&mut h, pa, pb);
    assert_eq!((rating(&h, a), rating(&h, b)), (4, 4), "both painted");
    assert_eq!(h.app.session.selection, sel, "painting doesn't select");
    drag(&mut h, pa, pb);
    assert_eq!((rating(&h, a), rating(&h, b)), (0, 0), "a stroke from a painted photo erases");

    let r = h.request("engine.execute", json!({"command": "tool.painter", "params": {"kind": "rating", "value": 9}}), T);
    assert_eq!(r["ok"], false, "{r}");
    let r = h.request("engine.execute", json!({"command": "tool.painter", "params": {"kind": "settings", "value": "no-such-preset"}}), T);
    assert_eq!(r["ok"], false, "{r}");
    h.request("ui.key", json!({"key": "escape"}), T);
    assert!(h.app.ui.lib.painter.is_none());
}

#[test]
fn painter_fills_the_target_collection() {
    let mut h = app("photoGrid");
    let a = h.app.session.visible_cloned()[0];
    exec(&mut h, "tool.painter", json!({"kind": "targetCollection"}));
    h.settle(SETTLE);
    let pa = center(&mut h, &format!("thumb:{}", a.0));
    drag(&mut h, pa, pa);
    assert!(crate::libtools::in_target(&h.app, a), "in the Quick Collection");
    drag(&mut h, pa, pa);
    assert!(!crate::libtools::in_target(&h.app, a), "erased");
}

#[test]
fn metadata_panel_edits_many_with_mixed_values() {
    let mut h = app("detail");
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "city": "Lyon", "title": "Same"}));
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[1], ids[2]], "city": "Nice", "title": "Same"}));
    exec(&mut h, "library.select", json!({"ids": ids, "active": ids[0]}));
    exec(&mut h, "panel.info", json!({}));
    exec(&mut h, "metadata.panelPreset", json!({"preset": "location"}));
    h.settle(SETTLE);
    let city = |h: &Headless, i: u64| h.app.session.catalog.photo(PhotoId(i)).unwrap().meta.city.clone();

    assert_eq!(h.request("ui.clickWidget", json!({"id": "field:city"}), T)["ok"], true);
    h.request("ui.key", json!({"key": "enter"}), T);
    assert_eq!((city(&h, ids[0]), city(&h, ids[2])), ("Lyon".into(), "Nice".into()));

    assert_eq!(h.request("ui.clickWidget", json!({"id": "field:city"}), T)["ok"], true);
    h.request("ui.text", json!({"text": "Arles"}), T);
    h.request("ui.key", json!({"key": "enter"}), T);
    assert!(ids.iter().all(|i| city(&h, *i) == "Arles"), "{:?}", ids.iter().map(|i| city(&h, *i)).collect::<Vec<_>>());

    let r = h.request("engine.execute", json!({"command": "metadata.panelPreset", "params": {"preset": "nope"}}), T);
    assert_eq!(r["ok"], false, "{r}");

    for (k, _) in crate::panels::metadata::PRESETS {
        exec(&mut h, "metadata.panelPreset", json!({"preset": k}));
        h.step();
    }
}

#[test]
fn select_all_in_a_metadata_field_selects_the_text_not_the_photos() {
    let mut h = app("photoGrid");
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "title": "One"}));
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[1]], "title": "Two"}));
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[2]], "title": "Three"}));
    exec(&mut h, "library.select", json!({"ids": [ids[0]], "active": ids[0]}));
    exec(&mut h, "panel.info", json!({}));
    exec(&mut h, "metadata.panelPreset", json!({"preset": "default"}));
    h.settle(SETTLE);
    let title = |h: &Headless, i: u64| h.app.session.catalog.photo(PhotoId(i)).unwrap().meta.title.clone();
    assert_eq!(h.request("ui.clickWidget", json!({"id": "field:title"}), T)["ok"], true);

    assert_eq!(h.request("ui.key", json!({"key": "a", "cmd": true}), T)["ok"], true);
    assert_eq!(h.app.session.selected(), vec![PhotoId(ids[0])], "the photo selection stays");

    let ctx = h.view.ctx.clone();
    assert!(crate::menubar::forward_to_text_field(&mut h.app, &ctx, Some("Cmd+A")));
    assert!(!crate::menubar::forward_to_text_field(&mut h.app, &ctx, Some("Cmd+Shift+E")), "other shortcuts run their command");
    h.settle(SETTLE);
    assert_eq!(h.app.session.selected(), vec![PhotoId(ids[0])], "the photo selection stays");

    h.request("ui.text", json!({"text": "Edited"}), T);

    exec(&mut h, "library.selectAll", json!({}));
    h.request("ui.key", json!({"key": "enter"}), T);
    h.settle(SETTLE);
    assert_eq!(title(&h, ids[0]), "Edited");
    assert_eq!((title(&h, ids[1]), title(&h, ids[2])), ("Two".into(), "Three".into()), "other photos keep their titles");
}

#[test]
fn the_filter_pill_and_the_info_overlay_do_not_overlap() {
    let mut h = app("detail");
    let first = h.app.session.visible_cloned()[0];
    exec(&mut h, "photo.rate", json!({"ids": [first.0], "rating": 5}));
    exec(&mut h, "library.select", json!({"ids": [first.0], "active": first.0}));
    exec(&mut h, "library.filter", json!({"rating": 4}));
    for overlay in [crate::state::InfoOverlay::Basic, crate::state::InfoOverlay::Exposure] {
        h.app.ui.info_overlay = overlay;
        h.settle(SETTLE);
        let rect = |h: &Headless, w: &str| h.app.widgets.iter().find(|(id, _)| id == w).map(|(_, r)| *r).unwrap_or_else(|| panic!("{w} drawn"));
        let (pill, info) = (rect(&h, "loupe:filters"), rect(&h, "canvas:infoOverlay"));
        assert!(!pill.intersects(info), "{overlay:?}: pill {pill:?} over the info overlay {info:?}");
    }
}

fn grid_cell_style_and_index_numbers(h: &mut Headless) {
    h.app.ui.dialog = None;
    h.step();
    let r = exec(h, "view.gridCellStyle", json!({"style": "expanded", "index": true}));
    assert_eq!(r, json!({"style": "expanded", "index": true, "badges": true}));
    let r = exec(h, "view.gridCellStyle", json!({}));
    assert_eq!(r["style"], "compact", "cycles");
    exec(h, "view.gridCellStyle", json!({"style": "expanded"}));
    h.settle(SETTLE);
    let first = h.app.session.visible_cloned()[0];
    center(h, &format!("cellIndex:{}", first.0));
    let r = h.request("engine.execute", json!({"command": "view.gridCellStyle", "params": {"style": "huge"}}), T);
    assert_eq!(r["ok"], false, "{r}");
}

fn grid_badges_for_keywords_and_collections(h: &mut Headless) {
    let first = h.app.session.visible_cloned()[0];
    exec(h, "photo.setMeta", json!({"ids": [first.0], "keywords": ["sea"]}));
    exec(h, "album.toggleTarget", json!({"ids": [first.0]}));
    h.settle(SETTLE);
    center(h, &format!("badge:keywords:{}", first.0));
    center(h, &format!("badge:collections:{}", first.0));
    exec(h, "view.gridCellStyle", json!({"badges": false}));
    h.step();
    h.step();
    let w = h.request("ui.widgets", json!({}), T);
    assert!(!w.to_string().contains(&format!("badge:keywords:{}", first.0)));
}

#[test]
fn grid_cells_show_badges_styles_and_index_numbers() {
    let mut h = app("squareGrid");
    grid_badges_for_crop_and_rotation_sit_on_the_photo(&mut h);
    grid_cell_style_and_index_numbers(&mut h);
    grid_badges_for_keywords_and_collections(&mut h);
}

fn grid_badges_for_crop_and_rotation_sit_on_the_photo(h: &mut Headless) {
    let first = h.app.session.visible_cloned()[0];
    exec(h, "library.select", json!({"ids": [first.0]}));
    exec(h, "crop.set", json!({"rect": [0.1, 0.1, 0.9, 0.9]}));
    exec(h, "photo.rotateRight", json!({"ids": [first.0]}));
    h.settle(SETTLE);
    center(h, &format!("badge:rotated:{}", first.0));
    center(h, &format!("badge:cropped:{}", first.0));

    exec(h, "view.cellExpanded", json!({}));
    assert_eq!(h.app.ui.lib.cell_style, crate::libtools::CellStyle::Expanded);
    exec(h, "view.cellIndex", json!({}));
    assert!(h.app.ui.lib.cell_index);
    exec(h, "view.cellBadges", json!({}));
    assert!(!h.app.ui.lib.cell_badges);
    exec(h, "dialog.viewOptions", json!({}));
    h.step();
    h.step();
    assert_eq!(h.app.ui.dialog, Some(crate::state::Dialog::ViewOptions));
    let r = h.request("ui.clickWidget", json!({"id": "check:viewOptions.badges"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(h.app.ui.lib.cell_badges, "the dialog's checkbox turns badges back on");
    let r = h.request("ui.clickWidget", json!({"id": "radio:viewOptions.compact"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(h.app.ui.lib.cell_style, crate::libtools::CellStyle::Compact);
}

#[test]
fn cropped_ignores_an_uncropped_edit() {
    let mut d = lcc_develop::DevelopSettings::default();
    assert!(!crate::panels::cells::cropped(&d));
    d.crop.geometry.angle = 2.0;
    assert!(crate::panels::cells::cropped(&d));
}

#[test]
fn plugin_fields_edit_every_selected_photo() {
    let _plugin = crate::tests_plugin_guard::Installed::claim("test.uifields");
    let manifest = r#"{"id":"test.uifields","name":"Jobs","version":"1.0.0","metadataFields":[{"key":"job","label":"Job","type":"text"}]}"#;
    let reply = r#"{"ok":{}}"#;
    let esc = |s: &str| s.replace('"', "\\\"");
    let src = format!(
        r#"(module (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const {rl}) (i64.const 32)) (i64.const 8192))))"#,
        m = esc(manifest),
        r = esc(reply),
        ml = manifest.len(),
        rl = reply.len()
    );
    let dir = lcc_testkit::TempDir::new("plugin-fields-ui");
    std::fs::create_dir_all(&dir).unwrap();
    let wasm = dir.join("fields.wasm");
    std::fs::write(&wasm, wat::parse_str(&src).unwrap()).unwrap();
    let mut h = app("detail");
    exec(&mut h, "plugin.install", json!({"path": wasm.display().to_string()}));
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    exec(&mut h, "plugin.setField", json!({"plugin": "test.uifields", "field": "job", "value": "A", "id": ids[0]}));
    exec(&mut h, "plugin.setField", json!({"plugin": "test.uifields", "field": "job", "value": "B", "id": ids[1]}));
    exec(&mut h, "library.select", json!({"ids": ids, "active": ids[0]}));
    exec(&mut h, "panel.info", json!({}));
    exec(&mut h, "metadata.panelPreset", json!({"preset": "minimal"}));
    h.settle(SETTLE);
    let job = |h: &Headless, i: u64| h.app.session.catalog.photo(PhotoId(i)).unwrap().plugin_fields.get("test.uifields/job").cloned();
    let widget = "pluginField:test.uifields:job";
    assert!(h.painted_text().iter().any(|t| t.contains(crate::panels::metadata::MIXED)), "the field reads mixed");

    assert_eq!(h.request("ui.clickWidget", json!({"id": widget}), T)["ok"], true);
    h.request("ui.key", json!({"key": "enter"}), T);
    assert_eq!((job(&h, ids[0]), job(&h, ids[1])), (Some(json!("A")), Some(json!("B"))));

    assert_eq!(h.request("ui.clickWidget", json!({"id": widget}), T)["ok"], true);
    h.request("ui.text", json!({"text": "C"}), T);
    h.request("ui.key", json!({"key": "enter"}), T);
    assert_eq!((job(&h, ids[0]), job(&h, ids[1])), (Some(json!("C")), Some(json!("C"))));
    let _ = std::fs::remove_dir_all(&dir);
}

/// An exported photo has a badge on the picture, shown without the pointer, and no second mark in the
/// cell's foot: nothing else in the cell changes. In both looks, and gone with the badges off.
#[test]
fn an_exported_photo_has_a_badge_and_nothing_else_in_its_cell() {
    for compact in [false, true] {
        let mut h = app("squareGrid");
        exec(&mut h, "view.compactLayout", json!({"on": compact}));
        // the foot's marks on every cell, not only a rated or selected one
        h.app.ui.settings.grid_badges = crate::state::GridBadges::Always;
        h.settle(SETTLE);
        h.step();
        let id = *h.app.session.visible_cloned().get(1).expect("a second photo");
        let rect_of = |h: &Headless, key: &str| h.app.widgets.iter().find(|(w, _)| w.as_str() == key).map(|(_, r)| *r);
        let cell = rect_of(&h, &format!("thumb:{}", id.0)).expect("the photo's cell");
        let badge_key = format!("badge:exported:{}", id.0);
        assert!(rect_of(&h, &badge_key).is_none(), "compact {compact}: not exported yet");
        let before = h.paint();
        h.app.session.catalog.apply(lcc_catalog::Op::SetExported { id, exported: Some("2026-03-04T05:06:07Z".into()) }).expect("mark exported");
        h.settle(SETTLE);
        h.step();
        let badge = rect_of(&h, &badge_key).unwrap_or_else(|| panic!("compact {compact}: the badge"));
        let after = h.paint();
        // the badge row: the photo's other badges move along to make room
        let row =
            h.app.widgets.iter().filter(|(w, _)| w.starts_with("badge:") && w.ends_with(&format!(":{}", id.0))).fold(badge, |a, (_, r)| a.union(*r));
        let w = after.size[0];
        let mut outside = 0;
        let mut where_ = egui::Rect::NOTHING;
        for y in cell.top().ceil() as usize..cell.bottom().floor() as usize {
            for x in cell.left().ceil() as usize..cell.right().floor() as usize {
                let i = y * w + x;
                if before.pixels.get(i) != after.pixels.get(i) && !row.expand(1.0).contains(egui::pos2(x as f32, y as f32)) {
                    outside += 1;
                    where_.extend_with(egui::pos2(x as f32, y as f32));
                }
            }
        }
        assert_eq!(outside, 0, "compact {compact}: only the badge row {row:?} differs in the cell {cell:?}, not {where_:?}");
        exec(&mut h, "view.gridCellStyle", json!({"badges": false}));
        h.step();
        h.step();
        let widgets = h.request("ui.widgets", json!({}), T);
        assert!(!widgets.to_string().contains(&badge_key), "compact {compact}: off with the badges");
    }
}
