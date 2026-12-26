//! Book, Print, Slideshow, Web and Map build their side columns from panels, as Library and Develop do: each block is
//! a panel with the shared header, `panel.show` / `panel.order` reach it, and its order is saved with the catalog.

use serde_json::json;

use crate::module::{self, ModuleId, PanelId};
use crate::panels::classic;
use crate::tests_classic::{click, demo, has, run};

const MODULES: [(&str, ModuleId); 5] = [
    ("module.book", ModuleId::Book),
    ("module.print", ModuleId::Print),
    ("module.slideshow", ModuleId::Slideshow),
    ("module.web", ModuleId::Web),
    ("module.map", ModuleId::Map),
];

/// Panels a module draws only sometimes: Print's Cells (a package's), Map's Search Results (after a search).
fn sometimes(p: PanelId) -> bool {
    matches!(p, PanelId::PrintCells | PanelId::MapResults)
}

fn on_screen(command: &str) -> crate::headless::Headless {
    let mut h = demo();
    run(&mut h, command, json!({}));
    run(&mut h, "panel.sides", json!({"show": true}));
    h.settle(std::time::Duration::from_secs(30));
    h
}

fn sides(m: ModuleId) -> Vec<&'static [PanelId]> {
    let m = module::get(m);
    [m.left_panels(), m.right_panels()].into_iter().filter(|s| !s.is_empty()).collect()
}

fn declared(m: ModuleId) -> Vec<PanelId> {
    let m = module::get(m);
    m.left_panels().iter().chain(m.right_panels()).copied().collect()
}

/// A block of each module's columns is a panel with the shared header, and the module lists them (its lists are not empty).
#[test]
fn each_modules_blocks_are_panels_with_the_shared_header() {
    for (command, id) in MODULES {
        let h = on_screen(command);
        let all = declared(id);
        assert!(!all.is_empty(), "{command}: lists panels");
        for p in all.into_iter().filter(|p| !sometimes(*p)) {
            assert!(has(&h, &format!("classicPanel:{}", p.key())), "{command}: {} has the panel header", p.key());
        }
    }
}

/// `panel.show` hides and shows a panel of any module, `panel.order` moves one, a fold keeps its panel's header, and
/// Window ▸ Left Panels and Right Panels list the module's own panels.
#[test]
fn panel_commands_and_the_window_menu_reach_each_modules_panels() {
    for (command, id) in MODULES {
        let mut h = on_screen(command);
        let first = declared(id).into_iter().find(|p| !sometimes(*p)).expect("a panel");
        let listed: Vec<String> =
            ["Left Panels", "Right Panels"].iter().flat_map(|sub| crate::tests_panels::window_panel_items(&h, sub)).map(|(id, _)| id).collect();
        for p in declared(id) {
            // (a panel that has nothing to show now, such as Print's Cells for a single image, is left out)
            let applies = module::panel_applies(&h.app, p);
            assert_eq!(listed.contains(&p.key()), applies, "{command}: Window lists {} exactly while it applies: {listed:?}", p.key());
        }

        // what Window leaves out is fixed by the state, not by the filter itself: one of Print's Layout and Cells, and
        // Map's Search Results before any search
        let has_key = |p: PanelId| listed.contains(&p.key());
        if id == ModuleId::Print {
            assert!(has_key(PanelId::PrintLayout) != has_key(PanelId::PrintCells), "Print lists exactly one of Layout and Cells: {listed:?}");
        }
        if id == ModuleId::Map {
            assert!(!has_key(PanelId::MapResults), "Map lists no Search Results before a search: {listed:?}");
        }

        // each side's panels: hide and show one, move one first
        for side in sides(id) {
            let shown: Vec<PanelId> = side.iter().copied().filter(|p| !sometimes(*p)).collect();
            let (first, second) = (shown[0], *shown.get(1).unwrap_or(&shown[0]));
            run(&mut h, "panel.show", json!({"panel": first.key(), "visible": false}));
            assert!(!has(&h, &format!("classicPanel:{}", first.key())), "{command}: {} is hidden", first.key());
            run(&mut h, "panel.show", json!({"panel": first.key(), "visible": true}));
            assert!(has(&h, &format!("classicPanel:{}", first.key())), "{command}: {} is back", first.key());
            let group = module::group_of(side).expect("a group");
            run(&mut h, "panel.order", json!({"order": [second.key()], "group": group.name}));
            assert_eq!(classic::ordered_all(&h.app, group.members)[0], second, "{command}: {} first in {}", second.key(), group.name);
            // and the column is drawn in that order: `second`'s header now sits above the others'
            if first != second {
                h.step();
                h.step();
                let y = |h: &mut crate::headless::Headless, p: PanelId| header_y(h, &format!("classicPanel:{}", p.key()));
                let (ys, yf) = (y(&mut h, second), y(&mut h, first));
                assert!(ys < yf, "{command}: {} is drawn above {} after panel.order ({ys} vs {yf})", second.key(), first.key());
            }
        }

        // folding from the header
        let target = format!("classicPanel:{}", first.key());
        let open = classic::is_open(&h.app, first);
        click(&mut h, &target);
        assert_eq!(classic::is_open(&h.app, first), !open, "{command}: the header folds {}", first.key());
    }
}

/// The right and left keys and their edges act as they did: `panel.toggle` takes a column away and brings it back.
#[test]
fn hiding_a_column_still_works_in_each_module() {
    for (command, id) in MODULES {
        let mut h = on_screen(command);
        let right = module::get(id).right_panels().iter().copied().find(|p| !sometimes(*p)).expect("a right panel");
        let header = format!("classicPanel:{}", right.key());
        assert!(has(&h, &header), "{command}: the right column is drawn");
        run(&mut h, "panel.toggle", json!({"edge": "right", "show": false}));
        assert!(!has(&h, &header), "{command}: the right column is away");
        run(&mut h, "panel.toggle", json!({"edge": "right", "show": true}));
        assert!(has(&h, &header), "{command}: and back");
    }
}

/// Library and Develop keep their lists, and each group has its own members (no panel is in two groups).
#[test]
fn library_and_develop_keep_their_panels_and_no_panel_is_in_two_groups() {
    for (m, left, right) in
        [(ModuleId::Library, module::LIBRARY_LEFT, module::LIBRARY_RIGHT), (ModuleId::Develop, module::DEVELOP_LEFT, module::DEVELOP_RIGHT)]
    {
        assert_eq!(module::get(m).left_panels(), left);
        assert_eq!(module::get(m).right_panels(), right);
    }
    // Library's and Develop's left columns still list their panels in their declared order and offer the same header menu
    for (command, left) in [("module.library", module::LIBRARY_LEFT), ("module.develop", module::DEVELOP_LEFT)] {
        let mut h = demo();
        run(&mut h, command, json!({}));
        run(&mut h, "panel.sides", json!({"show": true}));
        h.settle(std::time::Duration::from_secs(30));
        assert_eq!(classic::ordered_all(&h.app, left), left, "{command}: the declared order");
        h.view.ctx.enable_accesskit();
        let first = left.iter().copied().find(|p| has(&h, &format!("classicPanel:{}", p.key()))).expect("a left panel");
        h.request("ui.clickWidget", json!({"id": format!("classicPanel:{}", first.key()), "button": "right"}), crate::tests_classic::T);
        h.step();
        h.step();
        let seen = labels(&h);
        for entry in ["Solo Mode", "Expand All Panels", "Collapse All Panels"] {
            assert!(seen.iter().any(|l| l == entry), "{command}: the header menu has {entry}");
        }
    }
    let groups = module::groups();
    for (i, a) in groups.iter().enumerate() {
        for b in &groups[i + 1..] {
            // (Develop's tool strip is its right column and more, and Map's left column holds Library's pickers:
            // the same panels in two places by design)
            if a.module == b.module && a.module == ModuleId::Develop || a.name == "map.left" || b.name == "map.left" {
                continue;
            }
            if matches!(a.module, ModuleId::Library | ModuleId::Develop) && matches!(b.module, ModuleId::Library | ModuleId::Develop) {
                continue;
            }
            assert!(!a.members.iter().any(|p| b.members.contains(p)), "{} and {} share a panel", a.name, b.name);
        }
    }
}

/// The labels of the check boxes on screen (a menu's show and hide entries are some).
fn checkbox_labels(h: &crate::headless::Headless) -> Vec<String> {
    h.view
        .access
        .as_ref()
        .map(|u| {
            u.nodes.iter().filter(|(_, n)| n.role() == egui::accesskit::Role::CheckBox).filter_map(|(_, n)| n.label().map(str::to_string)).collect()
        })
        .unwrap_or_default()
}

/// The top edge of a widget on screen.
fn header_y(h: &mut crate::headless::Headless, id: &str) -> f64 {
    let w = h.request("ui.widgets", json!({}), crate::tests_classic::T);
    w["result"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["id"] == id))
        .and_then(|x| x["rect"][1].as_f64())
        .unwrap_or_else(|| panic!("{id} on screen"))
}

/// Every label a screen reader finds on screen.
fn labels(h: &crate::headless::Headless) -> Vec<String> {
    h.view.access.as_ref().map(|u| u.nodes.iter().filter_map(|(_, n)| n.label().map(str::to_string)).collect()).unwrap_or_default()
}

/// The header menu of each module's panels offers show and hide for the panels of its side, Solo Mode, and Expand and
/// Collapse All.
#[test]
fn each_modules_header_menu_offers_its_sides_panels_solo_and_expand_collapse() {
    for (command, id) in MODULES {
        let mut h = on_screen(command);
        h.view.ctx.enable_accesskit();
        let m = module::get(id);
        let right = m.right_panels();
        let header = right.iter().copied().find(|p| !sometimes(*p)).expect("a right panel");
        let r = h.request("ui.clickWidget", json!({"id": format!("classicPanel:{}", header.key()), "button": "right"}), crate::tests_classic::T);
        assert_eq!(r["ok"], true, "{command}: {r}");
        h.step();
        h.step();
        let seen = labels(&h);
        for entry in ["Solo Mode", "Expand All Panels", "Collapse All Panels"] {
            assert!(seen.iter().any(|l| l == entry), "{command}: the header menu has {entry}");
        }
        for p in right {
            let title = classic::title(*p);
            let listed = seen.iter().any(|l| l == title);
            if module::panel_applies(&h.app, *p) {
                assert!(listed, "{command}: the header menu lists {title} (show or hide)");
            } else {
                // (the word may also be on screen as a label elsewhere: only a menu check box counts)
                assert!(!checkbox_labels(&h).iter().any(|l| l == title), "{command}: the header menu leaves out {title}, which isn't drawn");
            }
        }
    }
}

/// F8 hides and shows each module's right column of panels, and the column keeps its width through that.
#[test]
fn the_right_key_and_the_width_work_with_panels_in_each_module() {
    for (command, id) in MODULES {
        let mut h = on_screen(command);
        let right = module::get(id).right_panels().iter().copied().find(|p| !sometimes(*p)).expect("a right panel");
        let header = format!("classicPanel:{}", right.key());
        h.app.ui.right_width = 333.0;
        h.step();
        assert!(has(&h, &header), "{command}: the right column is drawn");
        for (shown, said) in [(false, "F8 hides it"), (true, "F8 brings it back")] {
            let r = h.request("ui.key", json!({"key": "F8"}), crate::tests_classic::T);
            assert_eq!(r["ok"], true, "{command}: {r}");
            h.step();
            h.step();
            assert_eq!(has(&h, &header), shown, "{command}: {said}");
        }
        assert_eq!(h.app.ui.right_width, 333.0, "{command}: the width is kept");
        // The width is part of the saved interface state: a restart restores it.
        let saved = serde_json::to_value(&h.app.ui).expect("the interface state saves");
        let restored: crate::UiState = serde_json::from_value(saved).expect("the interface state loads");
        assert_eq!(restored.right_width, 333.0, "{command}: the width survives a restart");
    }
}
