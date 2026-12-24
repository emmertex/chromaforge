//! Remove's own selection (`spot.selection*`): the area a Remove spot works on, chosen with the brush, Subject, Sky,
//! Clothing, People, Object (a click or a box), Background or a colour key. It is stored on the spot
//! ([`lcc_develop::RemoveSelection`]), never as a mask: nothing is added to the mask list, and mask sync, copy and paste
//! never see it. The AI parts reuse the segmentation Masking uses, read straight into the selection.

use std::sync::Arc;

use lcc_develop::{DevelopSettings, Mask, MaskComponent, MaskOp, RemoveSelection, SelOp, SelStroke, Spot, SpotMode};
use lcc_geom::Point;
use serde_json::{Value, json};

use super::{CommandSpec, bad, bool_or, cmd, f64_or, has_active, str_param};
use crate::{PhotoId, Result, Session};

/// Most dabs the fill strokes compiled from a selection use.
const MAX_DABS: usize = 900;
/// Most dabs a selection painted with the brush alone is drawn with, before it falls back to the grid.
const MAX_STROKE_DABS: usize = 4000;
/// Long edge of the render an AI part or a colour key reads.
const READ_EDGE: usize = 1024;
/// Most points one brush part reads.
const MAX_BRUSH_POINTS: usize = 8192;

/// What the commands know about the photo's frame: its oriented size and the map from a grid cell to a render pixel.
struct Geo {
    ow: f64,
    oh: f64,
}

impl Geo {
    fn of(s: &Session, id: PhotoId) -> std::result::Result<Geo, String> {
        let p = s.catalog.photo(id).ok_or("no photo")?;
        let frame = crate::media::render_frame(p);
        Ok(Geo { ow: frame.ow.max(1.0), oh: frame.oh.max(1.0) })
    }
}

fn cell_centre(i: usize) -> Point {
    let n = RemoveSelection::SIDE;
    Point::new(((i % n) as f64 + 0.5) / n as f64, ((i / n) as f64 + 0.5) / n as f64)
}

/// The cells under a brush stroke: discs of radius `size` (a fraction of the long edge) along the points.
fn brush_cells(points: &[Point], size: f64, geo: &Geo) -> Vec<bool> {
    let n = RemoveSelection::SIDE;
    let mut cov = vec![false; n * n];
    let long = geo.ow.max(geo.oh);
    let size = if size.is_finite() { size.clamp(0.0005, 0.5) } else { 0.02 };
    // radii in cells, per axis
    let (rx, ry) = ((size * long / geo.ow * n as f64).max(0.75), (size * long / geo.oh * n as f64).max(0.75));
    let mut stamp = |p: Point| {
        if !(p.x.is_finite() && p.y.is_finite()) {
            return;
        }
        let (cx, cy) = (p.x * n as f64, p.y * n as f64);
        let (x0, x1) = ((cx - rx).floor().max(0.0) as usize, ((cx + rx).ceil().max(0.0) as usize).min(n.saturating_sub(1)));
        let (y0, y1) = ((cy - ry).floor().max(0.0) as usize, ((cy + ry).ceil().max(0.0) as usize).min(n.saturating_sub(1)));
        for y in y0..=y1 {
            for x in x0..=x1 {
                let (dx, dy) = ((x as f64 + 0.5 - cx) / rx, (y as f64 + 0.5 - cy) / ry);
                if dx * dx + dy * dy <= 1.0
                    && let Some(c) = cov.get_mut(y * n + x)
                {
                    *c = true;
                }
            }
        }
    };
    let mut last: Option<Point> = None;
    for p in points.iter().take(MAX_BRUSH_POINTS) {
        if let Some(l) = last {
            // fill the gap between two points (a quick drag) in steps of half a radius
            let (dx, dy) = ((p.x - l.x) * n as f64, (p.y - l.y) * n as f64);
            let steps = ((dx.hypot(dy) / (rx.min(ry) * 0.5)).ceil() as usize).min(256);
            for k in 1..steps {
                let t = k as f64 / steps as f64;
                stamp(Point::new(l.x + (p.x - l.x) * t, l.y + (p.y - l.y) * t));
            }
        }
        stamp(*p);
        last = Some(*p);
    }
    cov
}

/// A render of photo `id` as `settings` would show it (no spots, so nothing here depends on an earlier removal), with
/// `overlay` drawn: the pixels and their size, plus the map from a cell of the selection grid to a pixel.
fn render_read(
    s: &mut Session,
    id: PhotoId,
    mut settings: DevelopSettings,
    overlay: lcc_pipeline::Overlay,
    salt: &str,
) -> std::result::Result<(Vec<[u8; 3]>, usize, usize, lcc_geom::Affine), String> {
    let p = s.catalog.photo(id).ok_or("no photo")?;
    let frame = crate::media::render_frame(p);
    settings.spots.clear();
    let mut job = s.render_job(id, READ_EDGE, READ_EDGE, false, false).ok_or("no photo")?;
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in salt.bytes().chain(serde_json::to_string(&settings).unwrap_or_default().bytes()) {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    job.settings = Arc::new(settings);
    job.request.overlay = overlay;
    job.key ^= h ^ 0x7265_6d73_656c_0001;
    let img = job.run().rendered?.image;
    let (w, hh) = (img.width, img.height);
    let to_out = frame.norm_to_out(w, hh);
    let data: Vec<[u8; 3]> = img.data.iter().map(|p| [p[0], p[1], p[2]]).collect();
    Ok((data, w, hh, to_out))
}

/// The cells of the selection grid whose render pixel satisfies `inside`.
fn cells_where(px: &[[u8; 3]], w: usize, h: usize, to_out: &lcc_geom::Affine, inside: impl Fn(&[u8; 3]) -> bool) -> Vec<bool> {
    let n = RemoveSelection::SIDE;
    (0..n * n)
        .map(|i| {
            let o = to_out.apply(cell_centre(i));
            if !(o.x.is_finite() && o.y.is_finite()) || o.x < 0.0 || o.y < 0.0 {
                return false;
            }
            let (x, y) = (o.x as usize, o.y as usize);
            x < w && y < h && px.get(y * w + x).is_some_and(&inside)
        })
        .collect()
}

/// The area one of Masking's AI shapes selects, read through a throwaway mask that never reaches the photo's settings.
fn ai_cells(s: &mut Session, id: PhotoId, kind: &str, p: &Value, c: &str) -> Result<Vec<bool>> {
    let (shape_kind, params) = match kind {
        "clothing" => ("people", json!({"parts": ["clothes"]})),
        "object" => {
            let at = super::point(p, "at");
            let mut hint = p.get("points").cloned().unwrap_or_else(|| json!([]));
            let area = p.get("box").and_then(Value::as_array).and_then(|b| {
                let v: Vec<f64> = b.iter().filter_map(Value::as_f64).collect();
                (v.len() == 4).then(|| [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])])
            });
            if let Some(a) = area {
                // a box: the object at its centre, kept inside the box
                hint = json!([[(a[0] + a[2]) / 2.0, (a[1] + a[3]) / 2.0]]);
            } else if let Some(a) = at {
                hint = json!([[a.x, a.y]]);
            }
            if hint.as_array().is_none_or(|a| a.is_empty()) {
                return Err(bad(c, "Object needs a click (`at` or `points`) or a `box`"));
            }
            let exclude = p.get("exclude").cloned().unwrap_or_else(|| json!([]));
            let mut cells = ai_shape_cells(s, id, "object", &json!({"points": hint, "exclude": exclude}), c)?;
            if let Some(a) = area {
                for (i, v) in cells.iter_mut().enumerate() {
                    let q = cell_centre(i);
                    if q.x < a[0] || q.x > a[2] || q.y < a[1] || q.y > a[3] {
                        *v = false;
                    }
                }
            }
            return Ok(cells);
        }
        k @ ("subject" | "sky" | "background" | "people") => (k, json!({"parts": p.get("parts").cloned().unwrap_or_else(|| json!([]))})),
        other => return Err(bad(c, format!("unknown selection `{other}`"))),
    };
    ai_shape_cells(s, id, shape_kind, &params, c)
}

fn ai_shape_cells(s: &mut Session, id: PhotoId, shape_kind: &str, params: &Value, c: &str) -> Result<Vec<bool>> {
    use lcc_pipeline::{MaskView, Overlay};
    let mut shape = super::masks::shape_from(shape_kind, params, c)?;
    // the models run now, on this call (the app's background mode would only queue them)
    let background = std::mem::replace(&mut s.segmenter.background, false);
    let resolved = super::masks::resolve_ai(s, &mut shape, c);
    s.segmenter.background = background;
    resolved?;
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    d.masks = vec![Mask {
        id: 1,
        components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape }],
        ..Default::default()
    }];
    let overlay = Overlay::Mask { id: 1, view: MaskView::WhiteOnBlack, color: [255, 255, 255], opacity: 100 };
    let (px, w, h, to_out) = render_read(s, id, d, overlay, shape_kind).map_err(|e| bad(c, e))?;
    Ok(cells_where(&px, w, h, &to_out, |p| p[0] > 127))
}

/// A colour key: the cells whose colour is near the picked one (`rgb`, or the colour at `at`), judged by chroma first
/// so a green, blue or grey screen goes whatever its lighting.
fn key_cells(s: &mut Session, id: PhotoId, p: &Value, c: &str) -> Result<Vec<bool>> {
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    d.masks.clear();
    let (px, w, h, to_out) = render_read(s, id, d, lcc_pipeline::Overlay::None, "key").map_err(|e| bad(c, e))?;
    let target: [f64; 3] = if let Some(a) = p.get("rgb").and_then(Value::as_array).filter(|a| a.len() == 3) {
        let v: Vec<f64> = a.iter().filter_map(Value::as_f64).collect();
        if v.len() != 3 {
            return Err(bad(c, "`rgb` is three numbers, 0 to 255"));
        }
        [v[0].clamp(0.0, 255.0), v[1].clamp(0.0, 255.0), v[2].clamp(0.0, 255.0)]
    } else if let Some(at) = super::point(p, "at") {
        let o = to_out.apply(at);
        if !(o.x.is_finite() && o.y.is_finite()) || o.x < 0.0 || o.y < 0.0 || o.x as usize >= w || o.y as usize >= h {
            return Err(bad(c, "the colour to key is outside the photo"));
        }
        // the mean of a small square round the click
        let (cx, cy) = (o.x as usize, o.y as usize);
        let (mut sum, mut n) = ([0.0f64; 3], 0.0);
        for y in cy.saturating_sub(2)..=(cy + 2).min(h - 1) {
            for x in cx.saturating_sub(2)..=(cx + 2).min(w - 1) {
                if let Some(q) = px.get(y * w + x) {
                    (0..3).for_each(|k| sum[k] += f64::from(q[k]));
                    n += 1.0;
                }
            }
        }
        if n == 0.0 {
            return Err(bad(c, "the colour to key is outside the photo"));
        }
        [sum[0] / n, sum[1] / n, sum[2] / n]
    } else {
        return Err(bad(c, "Colour key needs `at` (a point on the photo) or `rgb`"));
    };
    let tol = f64_or(p, "tolerance", 30.0).clamp(0.0, 100.0) / 100.0 * 0.5;
    let yc = |r: f64, g: f64, b: f64| {
        let y = 0.299 * r + 0.587 * g + 0.114 * b;
        ((b - y) * 0.564 / 255.0, (r - y) * 0.713 / 255.0, y / 255.0)
    };
    let (tcb, tcr, ty) = yc(target[0], target[1], target[2]);
    Ok(cells_where(&px, w, h, &to_out, |q| {
        let (cb, cr, y) = yc(f64::from(q[0]), f64::from(q[1]), f64::from(q[2]));
        ((cb - tcb).powi(2) + (cr - tcr).powi(2) + (0.25 * (y - ty)).powi(2)).sqrt() <= tol
    }))
}

/// The dabs of a selection painted with the brush alone: exactly the brush's discs along each stroke, never anything
/// between two strokes. A dab has one radius, the finest brush used, so a wider stroke is covered by several of them.
/// `None` when a part was made another way, or it would take more than [`MAX_STROKE_DABS`].
fn stroke_dabs(sel: &RemoveSelection, geo: &Geo) -> Option<(Vec<Point>, f64)> {
    let (lo, hi) = super::masks::SPOT_SIZE;
    let strokes: Vec<(SelOp, &SelStroke, f64)> = sel
        .parts
        .iter()
        .map(|p| p.stroke.as_ref().filter(|s| s.size.is_finite() && !s.points.is_empty()).map(|s| (p.op, s, s.size.clamp(lo, hi))))
        .collect::<Option<_>>()?;
    let finest = strokes.iter().map(|(_, _, r)| *r).fold(f64::MAX, f64::min);
    // (taking some away cuts into dabs: finer ones follow the edge)
    let subtracts = strokes.iter().any(|(op, ..)| *op == SelOp::Subtract);
    let dab = if subtracts { (finest / 2.0).max(lo) } else { finest };
    // everything below is in units of the long edge, so a disc is round on the photo
    let long = geo.ow.max(geo.oh);
    let (sx, sy) = (geo.ow / long, geo.oh / long);
    let mut dabs: Vec<(f64, f64)> = Vec::new();
    for (op, stroke, r) in strokes {
        // the stroke's centres, the gaps of a quick drag filled
        let mut path: Vec<(f64, f64)> = Vec::new();
        for p in &stroke.points {
            if !(p.x.is_finite() && p.y.is_finite()) {
                continue;
            }
            let q = (p.x * sx, p.y * sy);
            if let Some(&l) = path.last() {
                let steps = (((q.0 - l.0).hypot(q.1 - l.1) / (r * 0.5)).ceil() as usize).min(MAX_STROKE_DABS);
                path.extend((1..steps).map(|k| {
                    let t = k as f64 / steps as f64;
                    (l.0 + (q.0 - l.0) * t, l.1 + (q.1 - l.1) * t)
                }));
            }
            path.push(q);
            if path.len() > MAX_STROKE_DABS {
                return None;
            }
        }
        match op {
            SelOp::Subtract => dabs.retain(|d| path.iter().all(|c| (d.0 - c.0).hypot(d.1 - c.1) >= r)),
            SelOp::Add => {
                for c in path {
                    dabs.push(c);
                    // rings of dabs out to the edge of a stroke wider than a dab, none reaching past it
                    let mut ring = r - dab;
                    while ring > dab * 0.25 {
                        let n = ((std::f64::consts::TAU * ring / dab).ceil() as usize).clamp(6, 256);
                        dabs.extend((0..n).map(|k| {
                            let a = k as f64 / n as f64 * std::f64::consts::TAU;
                            (c.0 + ring * a.cos(), c.1 + ring * a.sin())
                        }));
                        if dabs.len() > MAX_STROKE_DABS {
                            return None;
                        }
                        ring -= dab * 1.2;
                    }
                    if dabs.len() > MAX_STROKE_DABS {
                        return None;
                    }
                }
            }
        }
    }
    Some((dabs.into_iter().map(|d| Point::new(d.0 / sx, d.1 / sy)).collect(), dab))
}

/// The fill strokes of a selection. Painted with the brush alone, they are the brush's own dots ([`stroke_dabs`]);
/// else a grid of dabs close enough that their discs leave no gap, at most [`MAX_DABS`].
fn compile(sel: &RemoveSelection, geo: &Geo) -> (Vec<Point>, f64) {
    if sel.parts.is_empty() {
        return (Vec::new(), Spot::default().size);
    }
    if let Some(exact) = stroke_dabs(sel, geo) {
        return exact;
    }
    let n = RemoveSelection::SIDE;
    let cov = sel.coverage();
    let area = cov.iter().filter(|v| **v).count();
    if area == 0 {
        return (Vec::new(), Spot::default().size);
    }
    let step = ((area as f64 / MAX_DABS as f64).sqrt().ceil() as usize).max(2);
    let mut points = Vec::new();
    for y in (step / 2..n).step_by(step) {
        for x in (step / 2..n).step_by(step) {
            let hit = (y.saturating_sub(step / 2)..(y + step / 2 + 1).min(n))
                .any(|yy| (x.saturating_sub(step / 2)..(x + step / 2 + 1).min(n)).any(|xx| cov.get(yy * n + xx).copied().unwrap_or(false)));
            if hit {
                points.push(Point::new((x as f64 + 0.5) / n as f64, (y as f64 + 0.5) / n as f64));
            }
        }
    }
    let size = (step as f64 * 0.75 / n as f64).clamp(super::masks::SPOT_SIZE.0, super::masks::SPOT_SIZE.1);
    (points, size)
}

/// The selection's share of the photo (0..1).
pub(crate) fn share(sel: &RemoveSelection) -> f64 {
    let cov = sel.coverage();
    cov.iter().filter(|v| **v).count() as f64 / cov.len().max(1) as f64
}

fn spot_target(s: &Session, p: &Value, c: &str) -> Result<Option<usize>> {
    let n = s.active().and_then(|id| s.develop_of(id)).map_or(0, |d| d.spots.len());
    let i = super::index_opt(p, "index", c)?.or(s.active_spot);
    match i {
        Some(i) if i >= n => Err(bad(c, "no such spot")),
        i => Ok(i),
    }
}

fn parse_op(p: &Value, c: &str) -> Result<SelOp> {
    serde_json::from_value(p.get("op").cloned().unwrap_or(json!("add"))).map_err(|_| bad(c, "`op` is add or subtract"))
}

fn write_back(s: &mut Session, id: PhotoId, mut d: DevelopSettings, index: usize, label: &str) -> Result<Value> {
    let geo = Geo::of(s, id).map_err(|e| bad("spot.selection", e))?;
    let (points, size) = d.spots.get(index).and_then(|sp| sp.selection.as_ref()).map(|sel| compile(sel, &geo)).unwrap_or_default();
    let (parts, share_of) = d.spots.get(index).and_then(|sp| sp.selection.as_ref()).map(|sel| (sel.parts.len(), share(sel))).unwrap_or_default();
    if let Some(sp) = d.spots.get_mut(index) {
        sp.points = points;
        if !sp.points.is_empty() {
            sp.size = size;
        }
    }
    let dabs = d.spots.get(index).map_or(0, |sp| sp.points.len());
    s.set_develop(id, d, label)?;
    s.active_spot = Some(index);
    Ok(json!({"index": index, "parts": parts, "share": share_of, "dabs": dabs}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "spot.selection",
            "Add to the Remove Selection",
            [],
            None,
            "{index?, op: add|subtract, kind: brush|subject|sky|background|clothing|people|object|colour, points?, size?, at?, box?, rgb?, tolerance?, mode?} → {index, parts, share, dabs}",
            has_active,
            |s, p| {
                let c = "spot.selection";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let op = parse_op(p, c)?;
                let kind = str_param(p, "kind").unwrap_or("brush").to_string();
                let geo = Geo::of(s, id).map_err(|e| bad(c, e))?;
                let mut stroke = None;
                let cells = match kind.as_str() {
                    "brush" => {
                        let pts: Vec<Point> = p
                            .get("points")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter().filter_map(|q| Some(Point::new(q.get(0)?.as_f64()?, q.get(1)?.as_f64()?))).take(MAX_BRUSH_POINTS).collect()
                            })
                            .unwrap_or_default();
                        if pts.is_empty() {
                            return Err(bad(c, "a brush part needs `points`"));
                        }
                        let size = f64_or(p, "size", Spot::default().size);
                        let cells = brush_cells(&pts, size, &geo);
                        stroke = Some(SelStroke { points: pts, size });
                        cells
                    }
                    "colour" | "color" => key_cells(s, id, p, c)?,
                    k => ai_cells(s, id, k, p, c)?,
                };
                if !cells.iter().any(|v| *v) {
                    return Err(bad(c, "nothing was selected there"));
                }
                let label = match kind.as_str() {
                    "brush" => "Brush",
                    "colour" | "color" => "Colour key",
                    "subject" => "Subject",
                    "sky" => "Sky",
                    "background" => "Background",
                    "clothing" => "Clothing",
                    "people" => "People",
                    _ => "Object",
                };
                let mut part = RemoveSelection::part(op, label, &cells);
                part.stroke = stroke;
                let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
                let index = match spot_target(s, p, c)? {
                    Some(i) => i,
                    None => {
                        let mode = match str_param(p, "mode").unwrap_or("remove") {
                            "fill" => SpotMode::Fill,
                            "generate" => SpotMode::Generate,
                            "remove" => SpotMode::Remove,
                            m => return Err(bad(c, format!("mode must be remove, fill or generate, not `{m}`"))),
                        };
                        if d.spots.len() >= lcc_develop::MAX_SPOTS {
                            return Err(bad(c, "too many spots"));
                        }
                        d.spots.push(Spot { mode, feather: 30.0, ..Default::default() });
                        s.spot_picked = None;
                        d.spots.len() - 1
                    }
                };
                let sp = d.spots.get_mut(index).ok_or_else(|| bad(c, "no such spot"))?;
                // a spot painted as a stroke keeps that stroke as the selection's first part, so adding to it only adds
                if sp.selection.is_none() && !sp.points.is_empty() && matches!(sp.mode, SpotMode::Remove | SpotMode::Fill | SpotMode::Generate) {
                    let mut painted = RemoveSelection::part(SelOp::Add, "Brush", &brush_cells(&sp.points, sp.size, &geo));
                    painted.stroke = Some(SelStroke {
                        points: sp.points.iter().take(lcc_develop::remove_selection::MAX_SEL_STROKE_POINTS).copied().collect(),
                        size: sp.size,
                    });
                    let mut first = RemoveSelection::default();
                    if first.push(painted) {
                        sp.selection = Some(first);
                        // (its source was matched to the stroke alone)
                        sp.source_offset = None;
                    }
                }
                let sel = sp.selection.get_or_insert_with(RemoveSelection::default);
                if !sel.push(part) {
                    return Err(bad(c, format!("a selection keeps at most {} parts", RemoveSelection::MAX_PARTS)));
                }
                write_back(s, id, d, index, "Remove Selection")
            }
        ),
        cmd!("spot.selection.undo", "Undo Remove Selection Step", [], None, "{index?} → {index, parts, share, dabs}", has_active, |s, p| {
            let c = "spot.selection.undo";
            let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
            let index = spot_target(s, p, c)?.ok_or_else(|| bad(c, "no spot selected (give `index`)"))?;
            let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
            let sp = d.spots.get_mut(index).ok_or_else(|| bad(c, "no such spot"))?;
            let undone = sp.selection.as_mut().and_then(RemoveSelection::undo).is_some();
            if !undone {
                return Err(bad(c, "the spot has no selection steps"));
            }
            write_back(s, id, d, index, "Undo Remove Selection Step")
        }),
        cmd!("spot.selection.clear", "Clear the Remove Selection", [], None, "{index?}", has_active, |s, p| {
            let c = "spot.selection.clear";
            let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
            let index = spot_target(s, p, c)?.ok_or_else(|| bad(c, "no spot selected (give `index`)"))?;
            let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
            let keep = bool_or(p, "keepSpot", false);
            let sp = d.spots.get_mut(index).ok_or_else(|| bad(c, "no such spot"))?;
            sp.selection = None;
            sp.points.clear();
            if !keep {
                d.spots.remove(index);
                s.active_spot = None;
                s.set_develop(id, d, "Clear Remove Selection")?;
                return Ok(json!({"cleared": true}));
            }
            s.set_develop(id, d, "Clear Remove Selection")?;
            Ok(json!({"cleared": true}))
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_render_lens::{LENSES, crop_the_middle, demo_raw, near};

    /// The selection's frame is the photo as the user turned it (a turned photo has its sides swapped), and what it reads
    /// of the render maps a cell of the selection grid to the render's pixel through the whole (uncropped) frame the render
    /// draws, whatever the photo's crop and lens.
    #[test]
    fn the_selections_frame_is_the_turned_whole_photo_whatever_the_crop_and_lens() {
        for k in LENSES {
            let mut s = Session::new();
            let id = demo_raw(&mut s, k, |d| {
                crop_the_middle(d);
                d.orientation = lcc_geom::Orientation::Rotate90;
            });
            let geo = Geo::of(&s, id).unwrap();
            assert_eq!((geo.ow, geo.oh), (2000.0, 3000.0), "k {k:?}: the photo's sides, swapped by the turn");
            let settings = (*s.develop_of(id).unwrap()).clone();
            let (px, w, h, to_out) = render_read(&mut s, id, settings, lcc_pipeline::Overlay::None, "frame").unwrap();
            assert_eq!(px.len(), w * h, "k {k:?}");
            assert!(w < h && ((h as f64 / w as f64) - 1.5).abs() < 0.01, "k {k:?}: the render is the whole turned photo, not its crop: {w}x{h}");
            near(to_out.apply(Point::new(0.0, 0.0)), 0.0, 0.0, "the photo's first corner");
            near(to_out.apply(Point::new(1.0, 1.0)), w as f64, h as f64, "the photo's last corner");
        }
    }

    #[test]
    fn a_brush_part_covers_its_discs_and_compiles_to_dabs() {
        let geo = Geo { ow: 1000.0, oh: 1000.0 };
        let cells = brush_cells(&[Point::new(0.5, 0.5)], 0.05, &geo);
        let n = RemoveSelection::SIDE;
        assert!(cells[(n / 2) * n + n / 2]);
        assert!(!cells[0]);
        let mut sel = RemoveSelection::default();
        sel.push(RemoveSelection::part(SelOp::Add, "Brush", &cells));
        let (pts, size) = compile(&sel, &geo);
        assert!(!pts.is_empty() && pts.len() <= MAX_DABS);
        assert!(size > 0.0);
        assert!(pts.iter().all(|p| (p.x - 0.5).abs() < 0.1 && (p.y - 0.5).abs() < 0.1));
    }

    fn brushed(sel: &mut RemoveSelection, op: SelOp, points: &[(f64, f64)], size: f64) {
        let points: Vec<Point> = points.iter().map(|(x, y)| Point::new(*x, *y)).collect();
        let mut part = RemoveSelection::part(op, "Brush", &[]);
        part.stroke = Some(SelStroke { points, size });
        sel.push(part);
    }

    /// How far the dabs reach from the nearest of `centres`, in long-edge units on a square photo.
    fn reach(pts: &[Point], size: f64, centres: &[(f64, f64)]) -> f64 {
        pts.iter().map(|p| centres.iter().map(|(x, y)| (p.x - x).hypot(p.y - y)).fold(f64::MAX, f64::min) + size).fold(0.0, f64::max)
    }

    #[test]
    fn dots_painted_apart_stay_brush_sized_dots() {
        let geo = Geo { ow: 6000.0, oh: 6000.0 };
        let mut sel = RemoveSelection::default();
        brushed(&mut sel, SelOp::Add, &[(0.3, 0.3)], 0.002);
        brushed(&mut sel, SelOp::Add, &[(0.7, 0.6)], 0.002);
        let (pts, size) = compile(&sel, &geo);
        assert_eq!(pts.len(), 2, "{pts:?}");
        assert_eq!(size, 0.002);
        assert!(reach(&pts, size, &[(0.3, 0.3), (0.7, 0.6)]) <= 0.002 + 1e-9);
    }

    #[test]
    fn a_wider_brush_beside_a_fine_one_keeps_both_their_widths() {
        let geo = Geo { ow: 6000.0, oh: 6000.0 };
        let mut sel = RemoveSelection::default();
        brushed(&mut sel, SelOp::Add, &[(0.3, 0.3)], 0.002);
        brushed(&mut sel, SelOp::Add, &[(0.7, 0.6)], 0.02);
        let (pts, size) = compile(&sel, &geo);
        assert_eq!(size, 0.002);
        let wide: Vec<Point> = pts.iter().filter(|p| p.x > 0.5).copied().collect();
        let out = reach(&wide, size, &[(0.7, 0.6)]);
        assert!(out <= 0.02 + 1e-9 && out > 0.018, "the wide dot reaches its own edge, no further: {out}");
        // no gap inside it
        for i in 0..40 {
            let a = f64::from(i) / 40.0 * std::f64::consts::TAU;
            for k in 0..8 {
                let d = 0.017 * f64::from(k) / 8.0;
                let q = Point::new(0.7 + d * a.cos(), 0.6 + d * a.sin());
                assert!(wide.iter().any(|p| (p.x - q.x).hypot(p.y - q.y) <= size), "a hole at {q:?}");
            }
        }
    }

    #[test]
    fn subtract_takes_away_only_what_it_paints_over() {
        let geo = Geo { ow: 6000.0, oh: 6000.0 };
        let mut sel = RemoveSelection::default();
        brushed(&mut sel, SelOp::Add, &[(0.3, 0.3), (0.5, 0.3)], 0.01);
        brushed(&mut sel, SelOp::Subtract, &[(0.4, 0.3)], 0.02);
        let (pts, size) = compile(&sel, &geo);
        assert!(!pts.is_empty());
        assert!(pts.iter().all(|p| (p.x - 0.4).hypot(p.y - 0.3) >= 0.02));
        assert!(pts.iter().any(|p| p.x < 0.32) && pts.iter().any(|p| p.x > 0.48));
        assert!(size <= 0.01);
    }

    #[test]
    fn a_hostile_stroke_never_panics() {
        let geo = Geo { ow: 1.0, oh: 1.0 };
        let _ = brush_cells(&[Point::new(f64::NAN, 0.5), Point::new(1e300, -1e300), Point::new(0.5, 0.5)], f64::NAN, &geo);
        let (pts, _) = compile(&RemoveSelection::default(), &geo);
        assert!(pts.is_empty());
        let mut sel = RemoveSelection::default();
        brushed(&mut sel, SelOp::Add, &[(f64::NAN, 0.5), (1e300, -1e300), (0.5, 0.5)], f64::NAN);
        brushed(&mut sel, SelOp::Add, &[(0.5, 0.5), (1e300, 1e300)], 1e-300);
        brushed(&mut sel, SelOp::Subtract, &[(f64::INFINITY, 0.5)], 1e300);
        let (pts, size) = compile(&sel, &geo);
        assert!(pts.len() <= MAX_STROKE_DABS.max(MAX_DABS) && size.is_finite());
    }
}
