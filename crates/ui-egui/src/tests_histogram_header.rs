//! The histogram at the top of Library's and Develop's right column: its header in the Classic layout, its bar in the
//! Compact one, its place above the panels, and its fold, which each of the two modules keeps.

use std::time::Duration;

use egui::{Rect, Shape};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::module::{Column, ModuleId, PanelId, columns};
use crate::{LccApp, Services, UiState};

const T: Duration = Duration::from_secs(20);
const MODULES: [ModuleId; 2] = [ModuleId::Library, ModuleId::Develop];

fn run(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.step();
    h.step();
}

fn go(h: &mut Headless, m: ModuleId) {
    run(h, "module.switch", json!({"module": m.key()}));
    run(h, "panel.sides", json!({"show": true}));
    if m == ModuleId::Develop && h.app.ui.right != crate::state::RightPanel::Edit {
        run(h, "panel.edit", json!({}));
    }
}

fn demo(compact: bool) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1600.0], 1.0);
    h.settle(Duration::from_secs(120));
    if compact {
        run(&mut h, "view.compactLayout", json!({"on": true}));
    }
    h
}

fn rect(h: &Headless, id: &str) -> Option<Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn click(h: &mut Headless, id: &str) {
    assert!(h.click_as_user(id), "{id} is on screen");
    h.step();
}

fn right_click(h: &mut Headless, at: egui::Pos2) {
    assert_eq!(h.request("ui.click", json!({"x": at.x, "y": at.y, "button": "right"}), T)["ok"], true);
    h.step();
    h.step();
}

/// The right column that has the histogram above it, in `m`.
fn column(m: ModuleId) -> Column {
    columns().find(|c| c.module == m && c.has_histogram()).unwrap()
}

/// A panel header's widget.
fn header(p: PanelId) -> String {
    if p.is_edit_section() { format!("section:{}", p.key()) } else { format!("classicPanel:{}", p.key()) }
}

/// The column's panels on screen, top to bottom, with their headers.
fn panels(h: &Headless, c: &Column) -> Vec<(PanelId, Rect)> {
    let mut out: Vec<(PanelId, Rect)> = c.panels.iter().filter_map(|p| Some((*p, rect(h, &header(*p))?))).collect();
    out.sort_by(|a, b| a.1.top().total_cmp(&b.1.top()));
    out
}

/// What a header paints: its title's box from the header's right end, with its size, and its triangle's corners likewise.
fn painted(h: &Headless, r: Rect, name: &str) -> (Vec<(i32, i32, i32)>, Vec<Vec<(i32, i32)>>) {
    let at = |p: egui::Pos2| (((r.right() - p.x) * 10.0).round() as i32, ((p.y - r.top()) * 10.0).round() as i32);
    let (mut titles, mut triangles) = (Vec::new(), Vec::new());
    for s in h.view.painted_shapes() {
        match s {
            Shape::Text(t) if t.galley.job.text == name && r.contains(t.pos) => {
                let (x, y) = at(t.pos + egui::vec2(t.galley.size().x, 0.0));
                titles.push((x, y, (t.galley.job.sections[0].format.font_id.size * 10.0) as i32));
            }
            Shape::Path(p) if p.closed && p.points.len() == 3 && p.points.iter().all(|q| r.contains(*q)) => {
                triangles.push(p.points.iter().map(|q| at(*q)).collect());
            }
            _ => {}
        }
    }
    (titles, triangles)
}

#[test]
fn the_histogram_has_the_header_of_the_panels_under_it() {
    let mut h = demo(false);
    for m in MODULES {
        go(&mut h, m);
        for open in [false, true] {
            h.app.ui.set_histogram_open(m, open);
            run(&mut h, if open { "panel.expandAll" } else { "panel.collapseAll" }, json!({"side": "right"}));
            let r = rect(&h, "histogram:header").expect("the histogram's header");
            let (p, next) = panels(&h, &column(m))[0];
            assert_eq!((r.size(), r.x_range()), (next.size(), next.x_range()), "{m:?}, open {open}: as large as {}'s", p.key());
            let mine = painted(&h, r, crate::i18n::tr("Histogram"));
            let theirs = painted(&h, next, crate::i18n::tr(crate::panels::classic::title(p)));
            assert_eq!((mine.0.len(), mine.1.len()), (1, 1), "{m:?}, open {open}: one title, one triangle");
            assert_eq!(mine, theirs, "{m:?}, open {open}: drawn as {}'s", p.key());
        }
    }
}

#[test]
fn a_click_on_the_header_folds_and_unfolds_and_so_do_the_key_and_the_menu() {
    let mut h = demo(false);
    run(&mut h, "app.keymapSet", json!({"set": "classic"}));
    for m in MODULES {
        go(&mut h, m);
        let at = rect(&h, "histogram:header").expect("the header");
        let plot = |h: &Headless| rect(h, "histogram:plot").is_some();
        assert!(plot(&h), "{m:?}: unfolded to start with");
        for open in [false, true] {
            click(&mut h, "histogram:header");
            assert_eq!((h.app.ui.histogram, plot(&h)), (open, open), "{m:?}: a click on the header");
            assert_eq!(rect(&h, "histogram:header"), Some(at), "{m:?}: the header stays where it is");
        }
        for open in [false, true] {
            let r = h.request("ui.key", json!({"key": "0", "cmd": true}), T);
            assert_eq!(r["ok"], true, "{r}");
            h.step();
            h.step();
            assert_eq!(plot(&h), open, "{m:?}: the key");
        }
        for open in [false, true] {
            run(&mut h, "view.histogram", json!({}));
            assert_eq!((plot(&h), crate::menubar::checked(&h.app, "view.histogram")), (open, Some(open)), "{m:?}: the Window menu's command");
        }
    }
}

#[test]
fn only_the_display_menu_and_the_second_histograms_button_stay_under_the_plot() {
    let mut h = demo(false);
    for m in MODULES {
        go(&mut h, m);
        assert!(rect(&h, "histogram:fold").is_none() && rect(&h, "histogram:bar").is_none(), "{m:?}: the header is the one control that folds");
        let plot = rect(&h, "histogram:plot").unwrap();
        for id in ["histogram:display", "histogram:second"] {
            assert!(rect(&h, id).unwrap().top() >= plot.bottom(), "{m:?}: {id}");
        }
        let floats = h.app.widgets.iter().filter(|(w, _)| w == "histogram:float").count();
        assert_eq!(floats, 1, "{m:?}: one button that floats it");
    }
}

#[test]
fn the_float_button_is_on_the_header_and_the_header_docks_the_histogram_again() {
    let mut h = demo(false);
    for m in MODULES {
        go(&mut h, m);
        let at = rect(&h, "histogram:header").unwrap();
        for open in [true, false] {
            h.app.ui.set_histogram_open(m, open);
            h.step();
            h.step();
            let button = rect(&h, "histogram:float").unwrap();
            assert!(at.contains_rect(button) && button.right() < at.left() + 32.0, "{m:?}, open {open}: at the header's inner edge: {button:?}");
        }
        for dock in ["histogram:header", "histogram:float"] {
            click(&mut h, "histogram:float");
            h.settle(T);
            assert!(h.app.ui.histogram_floating && rect(&h, "window:histogram").is_some(), "{m:?}: it floats");
            assert_eq!(rect(&h, "histogram:header"), Some(at), "{m:?}: its header stays");
            assert!(!at.intersects(rect(&h, "histogram:plot").unwrap()), "{m:?}: the plot is in the window");
            click(&mut h, dock);
            assert!(!h.app.ui.histogram_floating && h.app.ui.histogram, "{m:?}: {dock} docks it");
            assert!(rect(&h, "window:histogram").is_none());
            assert!(rect(&h, "histogram:plot").unwrap().top() >= at.bottom(), "{m:?}: under its header again");
        }
    }
}

#[test]
fn a_floating_histogram_stays_when_the_module_changes() {
    let mut h = demo(false);
    go(&mut h, ModuleId::Develop);
    click(&mut h, "histogram:header");
    go(&mut h, ModuleId::Library);
    click(&mut h, "histogram:float");
    go(&mut h, ModuleId::Develop);
    h.settle(T);
    assert!(rect(&h, "window:histogram").is_some(), "folded in Develop before, it floats there too");
    click(&mut h, "histogram:header");
    assert!(rect(&h, "window:histogram").is_none(), "docked");
    let at = rect(&h, "histogram:header").unwrap();
    assert!(rect(&h, "histogram:plot").unwrap().top() >= at.bottom(), "under the header");
    // floated from a module with no histogram, it counts as shown there too
    click(&mut h, "histogram:header");
    go(&mut h, ModuleId::Map);
    assert!(!h.app.ui.histogram);
    assert_eq!(h.request("engine.execute", json!({"command": "view.histogram.float", "params": {"on": true}}), T)["ok"], true);
    assert!(h.app.ui.histogram, "shown");
}

#[test]
fn the_header_has_no_menu_and_the_plot_keeps_its_own() {
    let mut h = demo(false);
    for m in MODULES {
        go(&mut h, m);
        let r = rect(&h, "histogram:header").unwrap();
        for x in [r.left() + 16.0, r.center().x, r.right() - 16.0] {
            right_click(&mut h, egui::pos2(x, r.center().y));
            assert!(!egui::Popup::is_any_open(&h.view.ctx), "{m:?}: no menu at {x} in {r:?}");
            assert!(h.app.ui.histogram && !h.app.ui.histogram_floating, "{m:?}: and nothing else happens");
        }
        let plot = rect(&h, "histogram:plot").unwrap();
        right_click(&mut h, plot.center());
        assert!(egui::Popup::is_any_open(&h.view.ctx), "{m:?}: the plot's menu");
        assert_eq!(h.request("ui.key", json!({"key": "Escape"}), T)["ok"], true);
        h.step();
        h.step();
        // the panel under it does have the column's menu
        let (p, next) = panels(&h, &column(m))[0];
        right_click(&mut h, next.center());
        assert!(h.app.widgets.iter().any(|(w, _)| w.starts_with("columnMenu:")), "{m:?}: {}", p.key());
        assert!(!h.app.widgets.iter().any(|(w, _)| w == "columnMenu:show:histogram"), "{m:?}: which does not list the histogram");
        assert_eq!(h.request("ui.key", json!({"key": "Escape"}), T)["ok"], true);
        h.step();
        h.step();
    }
}

#[test]
fn the_histogram_stays_above_every_panel() {
    for compact in [false, true] {
        let mut h = demo(compact);
        for m in MODULES {
            go(&mut h, m);
            let what = format!("compact {compact}, {m:?}");
            run(&mut h, "panel.collapseAll", json!({"side": "right"}));
            if compact {
                // (the slim bar is what could be dragged there)
                h.app.ui.set_histogram_open(m, false);
                h.step();
                h.step();
            }
            let mine = if compact { "histogram:bar" } else { "histogram:header" };
            let c = column(m);
            let (at, before) = (rect(&h, mine).unwrap(), panels(&h, &c));
            let names = |l: &[(PanelId, Rect)]| l.iter().map(|(p, _)| *p).collect::<Vec<_>>();
            // its own header dragged down moves nothing
            let to = before.last().unwrap().1.center();
            assert_eq!(h.request("ui.dragWidget", json!({"id": mine, "toX": to.x, "toY": to.y, "steps": 12}), T)["ok"], true);
            h.settle(T);
            assert_eq!(names(&panels(&h, &c)), names(&before), "{what}: its header doesn't drag");
            assert_eq!(rect(&h, mine).map(|r| r.top()), Some(at.top()), "{what}");
            // a panel dropped on it is the first panel, still under it
            let last = before[2].0;
            let r = h.request("ui.dragWidget", json!({"id": header(last), "toX": at.center().x, "toY": at.top() + 2.0, "steps": 12}), T);
            assert_eq!(r["ok"], true, "{r}");
            h.settle(T);
            let after = panels(&h, &c);
            assert_eq!(after[0].0, last, "{what}: dropped at the top");
            assert!(after[0].1.top() >= rect(&h, mine).unwrap().bottom() - 0.5, "{what}: under the histogram");
            assert_eq!(rect(&h, mine).map(|r| r.top()), Some(at.top()), "{what}: which has not moved");
            // and the command can't move it either: it is in no group, and in the flat list it means nothing
            let group = if m == ModuleId::Library { "library.right" } else { "develop.edit" };
            assert!(h.app.run("panel.order", json!({"order": [last.key(), "histogram"], "group": group})).is_err(), "{what}");
            run(&mut h, "panel.order", json!({"order": [last.key(), "histogram", before[0].0.key()]}));
            assert_eq!(rect(&h, mine).map(|r| r.top()), Some(at.top()), "{what}: still where it was");
            assert!(panels(&h, &c).iter().all(|(_, r)| r.top() >= at.bottom() - 0.5), "{what}: above every panel");
            h.app.ui.set_histogram_open(m, true);
        }
    }
}

#[test]
fn solo_mode_opening_a_panel_and_expand_or_collapse_all_leave_the_histogram_alone() {
    let mut h = demo(false);
    for m in MODULES {
        go(&mut h, m);
        for open in [true, false] {
            h.app.ui.set_histogram_open(m, open);
            let same = |h: &mut Headless, what: &str| {
                h.step();
                h.step();
                assert_eq!((h.app.ui.histogram, rect(h, "histogram:plot").is_some()), (open, open), "{m:?}: {what}");
            };
            for (command, params) in [
                ("panel.collapseAll", json!({"side": "right"})),
                ("panel.expandAll", json!({"side": "right"})),
                ("panel.collapseAll", json!({})),
                ("panel.solo", json!({"side": "right", "on": true})),
            ] {
                run(&mut h, command, params);
                same(&mut h, command);
            }
            run(&mut h, "panel.collapseAll", json!({"side": "right"}));
            let first = panels(&h, &column(m))[0].0;
            click(&mut h, &header(first));
            assert!(h.app.ui.panel_open(m, first), "{m:?}: {} opens", first.key());
            same(&mut h, "opening a panel in Solo Mode");
            // and the other way: folding or unfolding the histogram folds no panel
            click(&mut h, "histogram:header");
            assert!(h.app.ui.panel_open(m, first), "{m:?}: the open panel stays open");
            click(&mut h, "histogram:header");
            run(&mut h, "panel.solo", json!({"side": "right", "on": false}));
        }
    }
}

#[test]
fn compact_keeps_the_bar_and_the_buttons_under_the_plot() {
    let mut h = demo(true);
    for m in MODULES {
        go(&mut h, m);
        assert!(rect(&h, "histogram:header").is_none(), "{m:?}: no header");
        let plot = rect(&h, "histogram:plot").unwrap();
        for id in ["histogram:display", "histogram:second", "histogram:float", "histogram:fold"] {
            assert!(rect(&h, id).unwrap().top() >= plot.bottom(), "{m:?}: {id} under the plot");
        }
        click(&mut h, "histogram:fold");
        assert!(!h.app.ui.histogram && rect(&h, "histogram:plot").is_none(), "{m:?}: folded");
        assert_eq!(rect(&h, "histogram:bar").unwrap().height(), 24.0, "{m:?}: to its slim bar");
        click(&mut h, "histogram:bar");
        assert!(rect(&h, "histogram:plot").is_some() && rect(&h, "histogram:bar").is_none(), "{m:?}: unfolded");
        for dock in ["histogram:bar", "histogram:float"] {
            click(&mut h, "histogram:float");
            assert!(h.app.ui.histogram_floating && rect(&h, "histogram:bar").is_some(), "{m:?}: it floats, and leaves its bar");
            click(&mut h, dock);
            assert!(!h.app.ui.histogram_floating, "{m:?}: {dock} docks it");
        }
    }
}

// ---- each module's own, saved ----

fn both(u: &UiState) -> [bool; 2] {
    MODULES.map(|m| u.histogram_open(m))
}

fn as_saved(u: &UiState) -> UiState {
    serde_json::from_value::<UiState>(serde_json::to_value(u).unwrap()).unwrap().sanitized()
}

#[test]
fn library_and_develop_each_keep_their_own_fold() {
    let mut h = demo(false);
    go(&mut h, ModuleId::Library);
    click(&mut h, "histogram:header");
    assert_eq!(both(&h.app.ui), [false, true], "folded in Library, before Develop was ever shown");
    go(&mut h, ModuleId::Develop);
    assert!(rect(&h, "histogram:plot").is_some(), "Develop's is unfolded");
    // by way of a module that has none
    go(&mut h, ModuleId::Map);
    assert_eq!(both(&h.app.ui), [false, true]);
    go(&mut h, ModuleId::Library);
    assert!(rect(&h, "histogram:plot").is_none(), "Library's is still folded");
    click(&mut h, "histogram:header");
    go(&mut h, ModuleId::Develop);
    click(&mut h, "histogram:header");
    assert_eq!(both(&h.app.ui), [true, false]);
    assert_eq!(both(&as_saved(&h.app.ui)), [true, false], "and after a restart");
    // a script that changes the module changes it as a switch does
    for m in [ModuleId::Library, ModuleId::Develop, ModuleId::Library] {
        let (view, right) = if m == ModuleId::Library { ("photoGrid", "none") } else { ("detail", "edit") };
        assert_eq!(h.request("ui.set", json!({"module": m.key(), "view": view, "right": right}), T)["ok"], true);
        h.step();
        assert_eq!(h.app.ui.module, m);
        assert_eq!((h.app.ui.histogram, both(&h.app.ui)), (m == ModuleId::Library, [true, false]), "{m:?}");
    }
    // where there is no histogram, the key is for both
    go(&mut h, ModuleId::Map);
    for on in [false, true] {
        h.app.ui.histogram = !on;
        run(&mut h, "view.histogram", json!({}));
        assert_eq!(both(&h.app.ui), [on; 2], "from Map");
    }
    // a script sets it for both, as it always did
    for on in [true, false] {
        assert_eq!(h.request("ui.set", json!({"histogram": on}), T)["ok"], true);
        assert_eq!(both(&h.app.ui), [on; 2]);
    }
}

#[test]
fn a_histogram_folded_before_each_module_had_its_own_is_folded_in_both() {
    for (module, folded) in [("library", true), ("develop", true), ("map", true), ("library", false)] {
        let old = json!({"module": module, "histogram": !folded, "columns": {"library.right": {"solo": true, "folded": ["metadata"]}}});
        let mut u = serde_json::from_value::<UiState>(old).unwrap().sanitized();
        assert_eq!(both(&u), [!folded; 2], "{module}, folded {folded}");
        // the first change in one module is that module's alone
        u.set_histogram_open(ModuleId::Library, folded);
        assert_eq!(both(&u), [folded, !folded], "{module}, folded {folded}");
        assert!(u.solo("library.right") && !u.panel_open(ModuleId::Library, PanelId::Metadata), "the panels' folds are as they were");
    }
    // a value that is none is dropped, not the file
    let bad = json!({"histogram": false, "columns": {"library.right": {"histogram": "yes"}, "library.left": {"histogram": true}}});
    let u = serde_json::from_value::<UiState>(bad).unwrap().sanitized();
    assert_eq!(both(&u), [false; 2]);
    assert!(u.columns.values().all(|c| c.histogram.is_none()), "{:?}", u.columns);
}

#[test]
fn the_fold_is_saved_with_the_catalog() {
    let s = lcc_testkit::TempDir::new("lc-ui-histogram-fold");
    let (a, b) = (s.join("a"), s.join("b"));
    let open = |h: &mut Headless, dir: &std::path::Path| {
        h.app.run("app.openLibrary", json!({"path": dir.to_string_lossy()})).unwrap();
        for _ in 0..20 {
            h.step();
        }
    };
    let saved = |dir: &std::path::Path| lcc_catalog::library::CatalogSettings::load(dir).panels.map_or(Value::Null, |p| p["folds"].clone());
    let app = LccApp::new(lcc_engine::Session::new().with_fs(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    open(&mut h, &a);
    run(&mut h, "module.switch", json!({"module": "library"}));
    run(&mut h, "view.histogram", json!({}));
    crate::panel_widths::flush(&mut h.app);
    assert_eq!(saved(&a)["library.right"]["histogram"], false);
    assert_eq!(saved(&a)["develop.right"]["histogram"], true);
    assert!(saved(&a)["library.left"].get("histogram").is_none(), "only a column that has one");
    open(&mut h, &b);
    assert_eq!(both(&h.app.ui), [false, true], "a new catalog starts with the last-used one's");
    run(&mut h, "view.histogram", json!({}));
    h.app.ui.set_histogram_open(ModuleId::Develop, false);
    open(&mut h, &a);
    assert_eq!(both(&h.app.ui), [false, true], "the first catalog's are back");
    // a value that is none is dropped, and the other column's is read
    let mut settings = lcc_catalog::library::CatalogSettings::load(&a);
    settings.panels =
        Some(json!({"folds": {"library.right": {"histogram": 3}, "develop.right": {"histogram": false}, "map.right": {"histogram": false}}}));
    drop(h);
    settings.save(&a).unwrap();
    let app = LccApp::new(lcc_engine::Session::new().with_fs(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    open(&mut h, &a);
    assert_eq!(both(&h.app.ui), [true, false]);
}
