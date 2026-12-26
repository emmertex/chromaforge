//! The side panels' headers in the Classic layout: read from what is painted, in every module.

use std::time::Duration;

use egui::{Rect, Shape};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::module::{Column, Edge, ModuleId, PanelId, columns};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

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

fn demo(size: [f32; 2]) -> Headless {
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() }), size, 1.0);
    h.settle(Duration::from_secs(120));
    h
}

fn rect(h: &Headless, id: &str) -> Option<Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// A panel's header as it is painted.
#[derive(Clone, Debug)]
struct Painted {
    r: Rect,
    /// The filled triangle's box, and whether it points down (open).
    triangle: (Rect, bool),
    /// Where a folded panel's triangle points: right (1) or left (-1).
    points: f32,
    /// The title's box, its size and its font's family.
    title: (Rect, f32, egui::FontFamily),
}

fn header_rect(h: &Headless, c: &Column, p: PanelId) -> Option<Rect> {
    match p {
        // (its title is a part of the header, as tall as it; the header is as wide as the column)
        PanelId::Navigator => {
            let mut r = rect(h, "sidebarSection:navigator")?;
            r.max.x = r.left() + if c.edge == Edge::Left { h.app.ui.left_width } else { h.app.ui.right_width };
            Some(r)
        }
        p if p.is_edit_section() => rect(h, &format!("section:{}", p.key())),
        p => rect(h, &format!("classicPanel:{}", p.key())),
    }
}

fn painted(h: &Headless, c: &Column, p: PanelId) -> Option<Painted> {
    let r = header_rect(h, c, p)?;
    let name = crate::i18n::tr(crate::panels::classic::title(p));
    let (mut triangles, mut titles) = (Vec::new(), Vec::new());
    // (the arrows of Navigator's zoom control are not its disclosure triangle)
    let mut outer = r;
    if p == PanelId::Navigator {
        outer.max.x = r.left() + 30.0;
    }
    for s in h.view.painted_shapes() {
        match s {
            Shape::Path(path) if path.closed && path.points.len() == 3 && path.fill.a() > 0 && path.points.iter().all(|q| outer.contains(*q)) => {
                let level = path.points.iter().any(|a| path.points.iter().filter(|b| (a.y - b.y).abs() < 0.01).count() == 2);
                let r = Rect::from_points(&path.points);
                // (two of its corners are on the side it points away from)
                let points = (r.center().x - path.points.iter().map(|q| q.x).sum::<f32>() / 3.0).signum();
                triangles.push((r, level, points));
            }
            Shape::Text(t) if t.galley.job.text == name && r.expand(1.0).contains(t.pos) => {
                let font = t.galley.job.sections[0].format.font_id.clone();
                titles.push((Rect::from_min_size(t.pos, t.galley.size()), font.size, font.family));
            }
            _ => {}
        }
    }
    assert_eq!(triangles.len(), 1, "{} draws one filled triangle in {r:?}: {triangles:?}", p.key());
    assert_eq!(titles.len(), 1, "{} draws its title once in {r:?}: {titles:?}", p.key());
    let (triangle, down, points) = triangles.remove(0);
    Some(Painted { r, triangle: (triangle, down), points, title: titles.remove(0) })
}

/// The headers of a column drawn now, top to bottom.
fn drawn(h: &Headless, c: &Column) -> Vec<(PanelId, Painted)> {
    let mut out: Vec<(PanelId, Painted)> = c.panels.iter().filter_map(|p| painted(h, c, *p).map(|x| (*p, x))).collect();
    out.sort_by(|a, b| a.1.r.top().total_cmp(&b.1.r.top()));
    out
}

/// The panels of a column that must be on screen: shown, and with something to show now. (My Photos, hidden unless it is
/// asked for, has a title of its own.)
fn expected(h: &Headless, c: &Column) -> Vec<PanelId> {
    let applies = |p: PanelId| {
        if p.is_edit_section() { crate::panels::edit::section_applies(&h.app, p) } else { crate::module::panel_applies(&h.app, p) }
    };
    c.panels.iter().copied().filter(|p| *p != PanelId::Sources && !h.app.ui.hidden_panels.contains(p) && applies(*p)).collect()
}

/// From the column's outer edge, which is the window's, to the middle of the triangle.
fn from_outer_edge(h: &Headless, c: &Column, x: &Painted) -> f32 {
    let at = x.triangle.0.center().x;
    if c.edge == Edge::Left { at } else { h.view.ctx.content_rect().right() - at }
}

/// From the column's outer edge to the nearest end of the title.
fn title_from_outer_edge(h: &Headless, c: &Column, x: &Painted) -> f32 {
    if c.edge == Edge::Left { x.title.0.left() } else { h.view.ctx.content_rect().right() - x.title.0.right() }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.6
}

fn folded(h: &mut Headless, on: bool) {
    run(h, if on { "panel.collapseAll" } else { "panel.expandAll" }, json!({}));
}

#[test]
fn every_side_panel_header_of_every_module_has_the_same_measures() {
    // (tall enough for every open panel of a column)
    let mut h = demo([1500.0, 9000.0]);
    let mut first: Option<Painted> = None;
    let mut titles: [Option<f32>; 2] = [None, None];
    let mut triangles: [Option<f32>; 2] = [None, None];
    for c in columns() {
        go(&mut h, c.module);
        for fold in [true, false] {
            folded(&mut h, fold);
            let all = drawn(&h, &c);
            for p in expected(&h, &c) {
                assert!(all.iter().any(|(q, _)| *q == p), "{}: {} is on screen (folded {fold})", c.name, p.key());
            }
            assert!(!all.is_empty(), "{}", c.name);
            for (p, x) in &all {
                let what = format!("{}, {} (folded {fold})", c.name, p.key());
                let same = first.get_or_insert_with(|| x.clone());
                assert_eq!(x.r.height(), 32.0, "{what}: height");
                assert_eq!((x.title.1, &x.title.2), (same.title.1, &same.title.2), "{what}: type");
                assert!(near(x.title.0.center().y, x.r.center().y), "{what}: title in the middle: {x:?}");
                assert!(near(x.triangle.0.center().y, x.r.center().y), "{what}: triangle in the middle: {x:?}");
                assert_eq!(x.triangle.1, !fold, "{what}: points down when open");
                let side = usize::from(c.edge == Edge::Right);
                if fold {
                    assert_eq!(x.points, if c.edge == Edge::Left { 1.0 } else { -1.0 }, "{what}: points into the window when folded");
                }
                // (some modules draw a one point frame around the column, and the triangle's box is half a point off its
                // middle when folded)
                let at = title_from_outer_edge(&h, &c, x);
                let title = *titles[side].get_or_insert(at);
                assert!((at - title).abs() < 1.6, "{what}: title {at} from the outer edge, elsewhere {title}");
                let at = from_outer_edge(&h, &c, x);
                let edge = *triangles[side].get_or_insert(at);
                assert!((at - edge).abs() < 1.6, "{what}: triangle {at} from the outer edge, elsewhere {edge}");
            }
        }
    }
    let [Some(left), Some(right)] = triangles else { panic!("both sides were seen: {triangles:?}") };
    assert!((left - right).abs() < 1.6, "as far from the edge on both sides: {left}, {right}");
    let [Some(left), Some(right)] = titles else { panic!("both sides were seen: {titles:?}") };
    assert!((left - right).abs() < 1.6, "the titles mirror each other: {left}, {right}");
}

#[test]
fn the_triangle_keeps_its_place_whatever_the_title_and_the_buttons() {
    let mut h = demo([1400.0, 2400.0]);
    for lang in [crate::i18n::Locale::En, crate::i18n::Locale::De] {
        h.app.ui.language = lang;
        crate::i18n::set_language(lang);
        for m in [ModuleId::Library, ModuleId::Develop] {
            go(&mut h, m);
            // the narrowest columns
            h.app.ui.left_width = crate::state::LEFT_WIDTH.min;
            h.app.ui.right_width = crate::state::RIGHT_WIDTH.min;
            folded(&mut h, true);
            h.step();
            h.step();
            for c in columns().filter(|c| c.module == m) {
                let all = drawn(&h, &c);
                assert!(!all.is_empty(), "{}", c.name);
                for (p, x) in &all {
                    let what = format!("{lang:?}, {}, {}: {x:?}", c.name, p.key());
                    assert!((from_outer_edge(&h, &c, x) - 16.5).abs() < 1.1, "{what}");
                    assert!(!x.title.0.expand(2.0).intersects(x.triangle.0), "{what}: the title is clear of the triangle");
                    let buttons: Vec<(String, Rect)> = h
                        .app
                        .widgets
                        .iter()
                        .filter(|(w, r)| {
                            ["icon:presetCreate", "icon:presetMore", "icon:folderAdd", "icon:albumNew"].contains(&w.as_str())
                                && x.r.contains(r.center())
                        })
                        .cloned()
                        .collect();
                    if matches!(p, PanelId::Presets | PanelId::Collections) {
                        assert!(!buttons.is_empty(), "{what} has its buttons");
                    }
                    for (w, r) in buttons {
                        assert!(!r.intersects(x.triangle.0) && !r.intersects(x.title.0), "{what}: {w} {r:?} is clear of both");
                    }
                }
            }
        }
    }
}

#[test]
fn the_eye_sits_at_the_inner_edge_and_each_does_its_own_job() {
    let mut h = demo([1400.0, 2400.0]);
    go(&mut h, ModuleId::Develop);
    run(&mut h, "develop.set", json!({"control": "vignette.amount", "value": -40.0}));
    folded(&mut h, true);
    let right = columns().find(|c| c.module == ModuleId::Develop && c.edge == Edge::Right).unwrap();
    let before = painted(&h, &right, PanelId::Effects).unwrap();
    // the pointer on the header shows the eye
    let at = before.r.center();
    assert_eq!(h.request("ui.move", json!({"x": at.x, "y": at.y}), T)["ok"], true);
    h.step();
    h.step();
    let eye = rect(&h, "sectionEye:effects").expect("the eye shows under the pointer");
    let x = painted(&h, &right, PanelId::Effects).unwrap();
    assert!(near(eye.center().x - x.r.left(), 16.0), "the eye is at the column's inner edge: {eye:?}, {x:?}");
    assert!(eye.right() < x.title.0.left() && x.title.0.right() < x.triangle.0.left(), "the eye, the title, the triangle: {eye:?}, {x:?}");
    // the eye switches the panel's effect and folds nothing
    let open = |h: &Headless| h.app.ui.panel_open(ModuleId::Develop, PanelId::Effects);
    let off = |h: &Headless| {
        let id = h.app.session.active().unwrap();
        serde_json::to_value(h.app.session.develop_of(id).unwrap()).unwrap()
    };
    let was = off(&h);
    click(&mut h, eye.center());
    assert!(!open(&h), "the eye doesn't unfold the panel");
    let now = off(&h);
    assert_ne!(now, was, "the eye switched the panel's effect off");
    // the triangle unfolds it and switches nothing
    let at = x.triangle.0.center();
    click(&mut h, at);
    assert!(open(&h), "the triangle unfolds the panel");
    assert_eq!(off(&h), now, "and leaves the switch alone");
}

#[test]
fn a_badge_sits_between_the_eye_and_the_title() {
    let mut h = demo([1400.0, 2400.0]);
    go(&mut h, ModuleId::Develop);
    run(&mut h, "view.gradingMode", json!({"mode": "witchcraft"}));
    folded(&mut h, true);
    let right = columns().find(|c| c.module == ModuleId::Develop && c.edge == Edge::Right).unwrap();
    for width in [crate::state::RIGHT_WIDTH.min, 400.0] {
        h.app.ui.right_width = width;
        h.step();
        h.step();
        let at = painted(&h, &right, PanelId::Hsl).expect("the HSL panel").r.center();
        assert_eq!(h.request("ui.move", json!({"x": at.x, "y": at.y}), T)["ok"], true);
        h.step();
        h.step();
        let x = painted(&h, &right, PanelId::Hsl).unwrap();
        let (eye, badge) = (rect(&h, "sectionEye:hsl").expect("its eye"), rect(&h, "sectionBadge:hsl").expect("its badge"));
        assert!(eye.right() < badge.left() && badge.right() < x.title.0.left(), "{width} wide: {eye:?}, {badge:?}, {x:?}");
        assert!(near(x.title.0.left() - badge.right(), 8.0), "{width} wide: the badge is beside the title: {badge:?}, {x:?}");
    }
}

fn click(h: &mut Headless, at: egui::Pos2) {
    let r = h.request("ui.click", json!({"x": at.x, "y": at.y}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

/// The heights of the lines in the divider's color across most of `r`, within `r`, one entry for each line painted.
fn lines(h: &Headless, r: Rect) -> Vec<f32> {
    let color = crate::theme::Tokens::get(&h.view.ctx).divider;
    let wide = |a: f32, b: f32| (b - a) > r.width() * 0.9;
    let mut out = Vec::new();
    for s in h.view.painted_shapes() {
        let ys = match s {
            Shape::LineSegment { points: [a, b], stroke } if stroke.color == color && a.y == b.y && wide(a.x.min(b.x), a.x.max(b.x)) => {
                vec![((a.x + b.x) / 2.0, a.y)]
            }
            Shape::Rect(q) if q.fill == color && q.rect.height() <= 2.0 && wide(q.rect.left(), q.rect.right()) => {
                vec![(q.rect.center().x, q.rect.center().y)]
            }
            Shape::Rect(q) if q.stroke.width > 0.0 && q.stroke.color == color && wide(q.rect.left(), q.rect.right()) => {
                vec![(q.rect.center().x, q.rect.top()), (q.rect.center().x, q.rect.bottom())]
            }
            _ => Vec::new(),
        };
        out.extend(ys.into_iter().filter(|(x, y)| r.x_range().contains(*x) && r.y_range().contains(*y)).map(|(_, y)| y));
    }
    out
}

#[test]
fn one_line_separates_two_neighboring_panels() {
    let mut h = demo([1500.0, 9000.0]);
    for c in columns() {
        go(&mut h, c.module);
        for fold in [true, false] {
            folded(&mut h, fold);
            for pair in drawn(&h, &c).windows(2) {
                let [(a, above), (b, below)] = pair else { continue };
                // folded: from the middle of one header to the middle of the next. Open: where the next panel starts
                let top = if fold { above.r.center().y } else { below.r.top() - 14.0 };
                let between = Rect::from_x_y_ranges(below.r.x_range(), top..=below.r.center().y);
                let found = lines(&h, between);
                assert_eq!(found.len(), 1, "{}, between {} and {} (folded {fold}): {found:?} in {between:?}", c.name, a.key(), b.key());
                if fold {
                    assert!(near(above.r.bottom(), below.r.top()), "{}: {} and {} touch: {above:?}, {below:?}", c.name, a.key(), b.key());
                }
            }
        }
    }
}

fn metadata_titles(h: &Headless) -> usize {
    let r = rect(h, "panel:right_panel").expect("the right column");
    let name = crate::i18n::tr("Metadata");
    h.view.painted_shapes().iter().filter(|s| matches!(s, Shape::Text(t) if t.galley.job.text == name && r.contains(t.pos))).count()
}

#[test]
fn the_metadata_panel_says_its_name_once() {
    let mut h = demo([1400.0, 2400.0]);
    go(&mut h, ModuleId::Library);
    folded(&mut h, false);
    assert!(rect(&h, "classicPanel:metadata").is_some());
    assert_eq!(metadata_titles(&h), 1, "Library's panel, in its header");
    go(&mut h, ModuleId::Develop);
    run(&mut h, "panel.info", json!({}));
    assert_eq!(metadata_titles(&h), 1, "the Info panel, which has no header, in its heading");
}

#[test]
fn compact_headers_stay_the_kits() {
    let mut h = demo([1500.0, 2400.0]);
    run(&mut h, "view.compactLayout", json!({"on": true}));
    let kit = crate::look::style_ctx(&h.view.ctx);
    for c in columns() {
        go(&mut h, c.module);
        folded(&mut h, true);
        for p in c.panels {
            let Some(r) = header_rect(&h, &c, *p) else {
                assert!(!expected(&h, &c).contains(p), "{}: {} is on screen", c.name, p.key());
                continue;
            };
            let what = format!("{}, {}", c.name, p.key());
            assert_eq!(r.height(), kit.grid.header_h, "{what}");
            // the kit's title, after its chevron at the left in both columns, and no Classic triangle
            let name = crate::i18n::tr(crate::panels::classic::title(*p));
            let mut titles = 0;
            for s in h.view.painted_shapes() {
                match s {
                    Shape::Text(t) if t.galley.job.text == name && r.contains(t.pos) => {
                        titles += 1;
                        assert_eq!(t.galley.job.sections[0].format.font_id.size, kit.text.title, "{what}: type");
                        assert!(near(t.pos.x - r.left(), kit.grid.margin + kit.grid.tick + kit.grid.pad), "{what}: title at {:?} in {r:?}", t.pos);
                    }
                    Shape::Path(path) if path.closed && path.points.len() == 3 && path.points.iter().all(|q| r.contains(*q)) => {
                        let size = Rect::from_points(&path.points).size();
                        assert!(size.min_elem() > 5.5 || size.max_elem() < 7.5, "{what}: Classic's triangle {path:?}");
                    }
                    _ => {}
                }
            }
            assert_eq!(titles, 1, "{what}: its title once");
        }
    }
}

#[test]
fn a_column_scrolled_sideways_keeps_its_triangles_and_titles_in_view() {
    let mut h = demo([1400.0, 1600.0]);
    go(&mut h, ModuleId::Library);
    run(&mut h, "album.create", json!({"name": "A collection with a name far too long for the narrowest column there is, and longer"}));
    h.app.ui.left_width = crate::state::LEFT_WIDTH.min;
    for _ in 0..5 {
        h.step();
    }
    let c = columns().find(|c| c.module == ModuleId::Library && c.edge == Edge::Left).unwrap();
    let before = painted(&h, &c, PanelId::Folders).unwrap();
    assert!(before.r.width() > h.app.ui.left_width, "the rows are wider than the column: {before:?}");
    let at = rect(&h, "classicPanel:collections").unwrap();
    assert_eq!(h.request("ui.move", json!({"x": 60.0, "y": at.bottom() + 20.0}), T)["ok"], true);
    assert_eq!(h.request("ui.scroll", json!({"dx": -60.0}), T)["ok"], true);
    for _ in 0..30 {
        h.step();
    }
    let after = painted(&h, &c, PanelId::Folders).unwrap();
    assert!(after.r.left() < before.r.left() - 20.0, "scrolled: {after:?}");
    assert!((from_outer_edge(&h, &c, &after) - from_outer_edge(&h, &c, &before)).abs() < 4.0, "the triangle stays: {before:?}, {after:?}");
    assert!((after.title.0.left() - before.title.0.left()).abs() < 4.0, "and so does the title: {before:?}, {after:?}");
}

#[test]
fn a_presets_panel_outside_a_side_column_keeps_its_own_header() {
    let mut h = demo([1400.0, 1000.0]);
    run(&mut h, "view.modernLayout", json!({"on": true}));
    run(&mut h, "panel.presets", json!({}));
    h.settle(T);
    let r = rect(&h, "panelHeader:presets").expect("Modern's Presets card");
    assert_eq!(r.height(), 28.0);
    let plus = rect(&h, "icon:presetCreate").expect("its Create button");
    assert!(near(plus.right(), r.right()), "at the right edge: {plus:?} in {r:?}");
}
