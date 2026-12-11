//! The Path and Lasso mask tools on the photo (#1613). Path: a click places an anchor (a straight edge from the
//! last one), a press-and-drag places one and pulls out its Bézier handles (mirrored; ⌥ / Alt pulls the leaving
//! handle alone), a click on an edge puts an anchor on it, anchors and handle ends drag (⌥ / Alt breaks a smooth
//! anchor's handles apart), ⌥-click on an anchor makes it a corner. Lasso: a drag traces an outline, smoothed into
//! anchors when let go, then edited as a Path. Every edit is a `mask.path*` command, one undo step per gesture.

use egui::{Color32, Pos2, Rect, Shape, Stroke, vec2};
use lcc_develop::path_mask::{PATH_FEATHER_MAX, PATH_GROW_MAX, flatten};
use lcc_develop::{DevelopSettings, MaskShape, PathNode};
use lcc_geom::Point;
use serde_json::json;

use super::detail::{CanvasMap, press_on_photo};
use crate::LccApp;
use crate::json_ext::JsonExt as _;
use crate::widgets::register;

/// What a Path drag holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathPart {
    /// The anchor itself (its handles move with it).
    Anchor,
    /// The leaving handle's end.
    Out,
    /// The arriving handle's end.
    In,
    /// The anchor just placed: the drag pulls its handles out.
    NewHandles,
}

/// How near (screen points) a press must be to an anchor, a handle's end or an edge to take it.
const GRAB: f32 = 8.0;

/// Where a path's pin sits: the middle of its anchors (`None` without any).
pub(crate) fn pin(nodes: &[PathNode]) -> Option<Point> {
    let pts: Vec<Point> = nodes.iter().map(|n| n.at).filter(|p| p.x.is_finite() && p.y.is_finite()).collect();
    if pts.is_empty() {
        return None;
    }
    let n = pts.len() as f64;
    Some(pts.iter().fold(Point::new(0.0, 0.0), |s, p| Point::new(s.x + p.x / n, s.y + p.y / n)))
}

/// The outline of `nodes` on screen: closed once there are three anchors, the line drawn so far before that.
fn outline(map: &CanvasMap, nodes: &[PathNode]) -> Vec<Pos2> {
    if nodes.len() >= 3 { flatten(nodes).iter().map(|p| map.screen(*p)).collect() } else { nodes.iter().map(|n| map.screen(n.at)).collect() }
}

/// `pts` (a closed outline) moved `d` screen points outward (negative: inward), each point along its corner's
/// mean normal: the guide of where the feather band starts or ends.
fn offset(pts: &[Pos2], d: f32) -> Vec<Pos2> {
    let n = pts.len();
    if n < 3 || !d.is_finite() {
        return Vec::new();
    }
    // the outline's turning: positive area is clockwise on screen (y down)
    let at = |i: usize| pts.get(i % n).copied().unwrap_or(Pos2::ZERO);
    let area: f32 = (0..n)
        .map(|i| {
            let (a, b) = (at(i), at(i + 1));
            a.x * b.y - b.x * a.y
        })
        .sum();
    let out = if area >= 0.0 { 1.0 } else { -1.0 };
    (0..n)
        .map(|i| {
            let (a, b, c) = (at(i + n - 1), at(i), at(i + 1));
            let e1 = (b - a).normalized();
            let e2 = (c - b).normalized();
            // outward normal of a clockwise outline: the edge turned left in screen space
            let n1 = vec2(e1.y, -e1.x);
            let n2 = vec2(e2.y, -e2.x);
            let m = (n1 + n2).normalized();
            if m.x.is_finite() && m.y.is_finite() { b + m * d * out } else { b }
        })
        .collect()
}

/// Draw component `ci` of mask `mid`, a Path, in `map`: its outline, and with `tools` the inner and outer edges of its
/// feather band, its anchors and its handles (registered for tests and the control channel as
/// `pathAnchor:{mask}:{comp}:{i}`, `pathHandle:{mask}:{comp}:{i}:out|in`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw(ui: &egui::Ui, p: &egui::Painter, map: &CanvasMap, mid: u32, ci: usize, shape: &MaskShape, tools: bool, alpha: u8) {
    let MaskShape::Path { nodes, feather, grow, .. } = shape else { return };
    let line = outline(map, nodes);
    let stroke = Stroke::new(1.0, Color32::from_white_alpha(alpha));
    if nodes.len() >= 3 {
        p.add(Shape::closed_line(line.clone(), stroke));
    } else if line.len() == 2 {
        p.add(Shape::line(line.clone(), stroke));
    }
    if !tools {
        return;
    }
    // the feather band's inner and outer edges (Grow moves both)
    let per_long = map.per_long();
    let half = (feather.clamp(0.0, 100.0) / 100.0 * PATH_FEATHER_MAX * 0.5) as f32 * per_long;
    let g = (grow.clamp(-100.0, 100.0) / 100.0 * PATH_GROW_MAX) as f32 * per_long;
    if nodes.len() >= 3 && (half > 0.5 || g.abs() > 0.5) {
        for d in [g - half, g + half] {
            let guide = offset(&line, d);
            if guide.len() >= 3 {
                let mut closed = guide.clone();
                closed.extend(guide.first().copied());
                p.add(Shape::dashed_line(&closed, Stroke::new(1.0, Color32::from_white_alpha(150)), 4.0, 3.0));
            }
        }
    }
    for (i, n) in nodes.iter().enumerate() {
        let a = map.screen(n.at);
        for (end, side) in [(n.out_handle(), "out"), (n.in_handle(), "in")] {
            if end == n.at {
                continue;
            }
            let h = map.screen(end);
            p.line_segment([a, h], Stroke::new(1.0, Color32::from_white_alpha(200)));
            p.circle_filled(h, 3.5, Color32::from_black_alpha(90));
            p.circle_stroke(h, 3.5, Stroke::new(1.5, Color32::WHITE));
            register(ui.ctx(), format!("pathHandle:{mid}:{ci}:{i}:{side}"), Rect::from_center_size(h, vec2(12.0, 12.0)));
        }
        let r = Rect::from_center_size(a, vec2(8.0, 8.0));
        // the first anchor filled: where the outline closes back to
        p.rect_filled(r, 0.0, if i == 0 { Color32::WHITE } else { Color32::from_black_alpha(120) });
        p.rect_stroke(r, 0.0, Stroke::new(1.5, Color32::WHITE), egui::StrokeKind::Middle);
        register(ui.ctx(), format!("pathAnchor:{mid}:{ci}:{i}"), Rect::from_center_size(a, vec2(14.0, 14.0)));
    }
}

/// The selected mask's Path the tool edits: (mask, component, anchors). The component picked in the panel if it is a
/// Path, else the mask's last Path.
fn target(app: &LccApp, d: &DevelopSettings) -> Option<(u32, usize, Vec<PathNode>)> {
    if app.ui.mask_new.is_some() {
        return None;
    }
    let m = d.masks.iter().find(|m| Some(m.id) == app.session.active_mask)?;
    let is_path = |k: usize| m.components.get(k).is_some_and(|c| matches!(c.shape, MaskShape::Path { .. }));
    let k = app
        .ui
        .active_mask_component
        .filter(|k| is_path(*k))
        .or_else(|| m.components.iter().rposition(|c| matches!(c.shape, MaskShape::Path { .. })))?;
    match &m.components.get(k)?.shape {
        MaskShape::Path { nodes, .. } => Some((m.id, k, nodes.clone())),
        _ => None,
    }
}

/// The anchor or handle end of `nodes` under `q` (screen): handles first (they sit off the outline), then anchors.
fn grab(map: &CanvasMap, nodes: &[PathNode], q: Pos2) -> Option<(usize, PathPart)> {
    let mut best: Option<(f32, usize, PathPart)> = None;
    let mut take = |d: f32, i: usize, part: PathPart| {
        if d < GRAB && best.is_none_or(|b| d < b.0) {
            best = Some((d, i, part));
        }
    };
    for (i, n) in nodes.iter().enumerate() {
        if n.h_out != Point::default() {
            take(map.screen(n.out_handle()).distance(q) - 0.5, i, PathPart::Out);
        }
        if n.h_in != Point::default() {
            take(map.screen(n.in_handle()).distance(q) - 0.5, i, PathPart::In);
        }
        take(map.screen(n.at).distance(q), i, PathPart::Anchor);
    }
    best.map(|(_, i, part)| (i, part))
}

/// The points of the edge from anchor `a` to anchor `b`, as the outline draws it.
fn edge_points(a: &PathNode, b: &PathNode) -> Vec<Point> {
    if a.h_out == Point::default() && b.h_in == Point::default() {
        return vec![a.at, b.at];
    }
    let (p0, p1, p2, p3) = (a.at, a.out_handle(), b.in_handle(), b.at);
    let steps = lcc_develop::path_mask::CURVE_STEPS;
    (0..=steps)
        .map(|k| {
            let t = k as f64 / steps as f64;
            let u = 1.0 - t;
            let (w0, w1, w2, w3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            Point::new(w0 * p0.x + w1 * p1.x + w2 * p2.x + w3 * p3.x, w0 * p0.y + w1 * p1.y + w2 * p2.y + w3 * p3.y)
        })
        .collect()
}

/// The edge of a closed path (3+ anchors) under `q`: the index of the anchor it leaves.
fn edge_at(map: &CanvasMap, nodes: &[PathNode], q: Pos2) -> Option<usize> {
    let n = nodes.len();
    if n < 3 {
        return None;
    }
    let mut best: Option<(f32, usize)> = None;
    for i in 0..n {
        let (Some(a), Some(b)) = (nodes.get(i), nodes.get((i + 1) % n)) else { continue };
        let pts: Vec<Pos2> = edge_points(a, b).iter().map(|p| map.screen(*p)).collect();
        for w in pts.windows(2) {
            let (Some(&s), Some(&e)) = (w.first(), w.get(1)) else { continue };
            let d = seg_dist(q, s, e);
            if d < GRAB && best.is_none_or(|b| d < b.0) {
                best = Some((d, i));
            }
        }
    }
    best.map(|b| b.1)
}

fn seg_dist(q: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let l2 = ab.length_sq();
    let t = if l2 > 0.0 { ((q - a).dot(ab) / l2).clamp(0.0, 1.0) } else { 0.0 };
    q.distance(a + ab * t)
}

fn set(v: &mut serde_json::Value, key: &str, value: serde_json::Value) {
    if let Some(o) = v.as_object_mut() {
        o.insert(key.into(), value);
    }
}

fn ids(mid: Option<u32>, comp: Option<usize>) -> serde_json::Value {
    let mut v = json!({});
    if let Some(m) = mid {
        set(&mut v, "id", json!(m));
    }
    if let Some(c) = comp {
        set(&mut v, "component", json!(c));
    }
    v
}

/// The Path or Lasso tool at work on the photo (`app.ui.tool` is `path` or `lasso`), with `p` to draw on.
pub(crate) fn interact(app: &mut LccApp, ui: &egui::Ui, resp: &egui::Response, map: &CanvasMap, d: &DevelopSettings, p: &egui::Painter) {
    let target = target(app, d);
    let mid = target.as_ref().map(|t| t.0);
    let comp = target.as_ref().map(|t| t.1);
    let nodes = target.as_ref().map(|t| t.2.clone()).unwrap_or_default();
    let mmap = map.for_mask_id(d, mid);
    let alt = ui.input(|i| i.modifiers.alt);
    if app.ui.tool == "lasso" {
        return lasso(app, ui, resp, &mmap, mid, comp, p);
    }
    let hover = resp.hover_pos();
    if let Some(h) = hover {
        let icon = if app.ui.path_drag.is_some() || grab(&mmap, &nodes, h).is_some() { egui::CursorIcon::Move } else { egui::CursorIcon::Crosshair };
        ui.ctx().set_cursor_icon(icon);
        // the edge the next anchor will join: from the last anchor to the pointer and back to the first
        if app.ui.path_drag.is_none()
            && let Some(last) = nodes.last()
            && grab(&mmap, &nodes, h).is_none()
            && edge_at(&mmap, &nodes, h).is_none()
        {
            let s = Stroke::new(1.0, Color32::from_white_alpha(120));
            p.add(Shape::dashed_line(&[mmap.screen(last.at), h], s, 4.0, 3.0));
            if let Some(first) = nodes.first().filter(|_| nodes.len() >= 2) {
                p.add(Shape::dashed_line(&[h, mmap.screen(first.at)], s, 4.0, 3.0));
            }
        }
    }
    let press = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos());
    // a click: on an anchor, ⌥ makes it a corner; on an edge, an anchor there; elsewhere on the photo, the next anchor
    if resp.clicked()
        && let Some(q) = press
    {
        if let Some((i, _)) = grab(&mmap, &nodes, q) {
            if alt {
                let mut v = ids(mid, comp);
                set(&mut v, "index", json!(i));
                set(&mut v, "corner", json!(true));
                let _ = app.run("mask.pathMove", v);
            }
            return;
        }
        if !press_on_photo(ui, resp, map) {
            return;
        }
        let n = mmap.norm(q);
        let mut v = ids(mid, comp);
        set(&mut v, "at", json!([n.x, n.y]));
        if let Some(e) = edge_at(&mmap, &nodes, q) {
            set(&mut v, "insert", json!(e));
        }
        let r = app.run("mask.pathPoint", v);
        placed(app, ui, r);
        return;
    }
    if resp.drag_started()
        && app.ui.path_drag.is_none()
        && let Some(q) = press
    {
        if let (Some(m), Some(k), Some((i, part))) = (mid, comp, grab(&mmap, &nodes, q)) {
            let _ = app.run("develop.beginInteraction", json!({"label": "Edit Path"}));
            app.ui.path_drag = Some((m, k, i, part));
        } else if press_on_photo(ui, resp, map) {
            let n = mmap.norm(q);
            let mut v = ids(mid, comp);
            set(&mut v, "at", json!([n.x, n.y]));
            if let Some(e) = edge_at(&mmap, &nodes, q) {
                set(&mut v, "insert", json!(e));
            }
            let _ = app.run("develop.beginInteraction", json!({"label": "Add Path Point"}));
            match app.run("mask.pathPoint", v) {
                Ok(r) => {
                    let (k, i) = (r.field("component").as_u64().unwrap_or(0) as usize, r.field("index").as_u64().unwrap_or(0) as usize);
                    placed(app, ui, Ok(r));
                    if let Some(m) = app.session.active_mask {
                        app.ui.path_drag = Some((m, k, i, PathPart::NewHandles));
                    }
                }
                Err(e) => {
                    let _ = app.run("develop.endInteraction", json!({}));
                    app.toast_error(ui.ctx(), e);
                }
            }
        }
        return;
    }
    if resp.dragged()
        && let (Some((m, k, i, part)), Some(q)) = (app.ui.path_drag, resp.interact_pointer_pos())
    {
        let mmap = map.for_mask_id(d, Some(m));
        let n = mmap.norm(q);
        let at = d
            .masks
            .iter()
            .find(|x| x.id == m)
            .and_then(|x| x.components.get(k))
            .and_then(|c| match &c.shape {
                MaskShape::Path { nodes, .. } => nodes.get(i).map(|n| n.at),
                _ => None,
            })
            .unwrap_or(n);
        let rel = [n.x - at.x, n.y - at.y];
        let mut v = json!({"id": m, "component": k, "index": i});
        match part {
            PathPart::Anchor => set(&mut v, "at", json!([n.x, n.y])),
            PathPart::Out => {
                set(&mut v, "out", json!(rel));
                set(&mut v, "mirror", json!(!alt));
            }
            PathPart::In => {
                set(&mut v, "in", json!(rel));
                set(&mut v, "mirror", json!(!alt));
            }
            // a new anchor's handles: the leaving one follows the pointer, the arriving one mirrors it (⌥: left alone)
            PathPart::NewHandles => {
                set(&mut v, "out", json!(rel));
                set(&mut v, "mirror", json!(!alt));
            }
        }
        let _ = app.run("mask.pathMove", v);
    }
    if (resp.drag_stopped() || !ui.input(|i| i.pointer.primary_down())) && app.ui.path_drag.take().is_some() {
        let _ = app.run("develop.endInteraction", json!({}));
    }
}

/// After an anchor is placed: a mask made for it is now the one edited, and its Path the component.
fn placed(app: &mut LccApp, ui: &egui::Ui, r: Result<serde_json::Value, String>) {
    match r {
        Ok(r) => {
            app.ui.mask_new = None;
            app.ui.active_mask_component = r.field("component").as_u64().map(|k| k as usize);
        }
        Err(e) => app.toast_error(ui.ctx(), e),
    }
}

/// The Lasso: a drag traces an outline (drawn as it goes); let go, it becomes the Path's anchors and the Path tool
/// takes over to edit them.
#[allow(clippy::too_many_arguments)]
fn lasso(app: &mut LccApp, ui: &egui::Ui, resp: &egui::Response, mmap: &CanvasMap, mid: Option<u32>, comp: Option<usize>, p: &egui::Painter) {
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    if resp.drag_started() {
        app.ui.lasso_trace.clear();
        if !press_on_photo(ui, resp, mmap) {
            return;
        }
        if let Some(q) = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos()) {
            app.ui.lasso_trace.push(mmap.norm(q));
        }
    }
    if resp.dragged()
        && !app.ui.lasso_trace.is_empty()
        && let Some(q) = resp.interact_pointer_pos()
        && app.ui.lasso_trace.last().is_none_or(|l| mmap.screen(*l).distance(q) >= 2.0)
        && app.ui.lasso_trace.len() < lcc_develop::path_mask::MAX_LASSO_POINTS
    {
        app.ui.lasso_trace.push(mmap.norm(q));
    }
    if app.ui.lasso_trace.len() >= 2 {
        let pts: Vec<Pos2> = app.ui.lasso_trace.iter().map(|q| mmap.screen(*q)).collect();
        p.add(Shape::line(pts.clone(), Stroke::new(2.5, Color32::from_black_alpha(120))));
        p.add(Shape::line(pts, Stroke::new(1.2, Color32::WHITE)));
        if let (Some(a), Some(b)) = (app.ui.lasso_trace.first(), app.ui.lasso_trace.last()) {
            p.add(Shape::dashed_line(&[mmap.screen(*b), mmap.screen(*a)], Stroke::new(1.0, Color32::from_white_alpha(150)), 4.0, 3.0));
        }
    }
    if resp.drag_stopped() && !app.ui.lasso_trace.is_empty() {
        let trace = std::mem::take(&mut app.ui.lasso_trace);
        let mut v = ids(mid, comp);
        set(&mut v, "points", json!(trace.iter().map(|q| [q.x, q.y]).collect::<Vec<_>>()));
        // (a trace too short to outline anything makes nothing, and there is nothing to say)
        if let Ok(r) = app.run("mask.pathLasso", v) {
            placed(app, ui, Ok(r));
            // edited as a Path from here on
            app.ui.tool = "path".into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pin_is_the_middle_of_the_anchors() {
        let nodes = [PathNode::corner(Point::new(0.0, 0.0)), PathNode::corner(Point::new(1.0, 0.0)), PathNode::corner(Point::new(0.5, 1.5))];
        assert_eq!(pin(&nodes), Some(Point::new(0.5, 0.5)));
        assert_eq!(pin(&[]), None);
    }

    #[test]
    fn offset_moves_a_square_out_and_in() {
        let sq = [Pos2::new(0.0, 0.0), Pos2::new(10.0, 0.0), Pos2::new(10.0, 10.0), Pos2::new(0.0, 10.0)];
        let out = offset(&sq, 1.0);
        assert!(out[0].x < 0.0 && out[0].y < 0.0, "{out:?}");
        let inn = offset(&sq, -1.0);
        assert!(inn[0].x > 0.0 && inn[0].y > 0.0, "{inn:?}");
        // the other way round gives the same
        let rev: Vec<Pos2> = sq.iter().rev().copied().collect();
        let out = offset(&rev, 1.0);
        assert!(out[3].x < 0.0 && out[3].y < 0.0, "{out:?}");
        assert!(offset(&sq[..2], 1.0).is_empty());
        assert!(offset(&sq, f32::NAN).is_empty());
    }
}
