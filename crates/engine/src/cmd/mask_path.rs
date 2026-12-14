//! Path masks (issue #1613): an outline placed anchor by anchor (straight edges, or Bézier curves pulled out of an
//! anchor) or traced freehand (a lasso, smoothed into anchors by [`lcc_develop::path_mask::from_lasso`]). The commands
//! work on a mask's Path component: the one named, else the mask's last Path, else a new one (by `op`); with no mask
//! selected the first anchor or trace makes a mask.

use lcc_develop::path_mask::{MAX_PATH_NODES, from_lasso, straighten};
use lcc_develop::{MAX_MASK_COMPONENTS, MAX_MASKS, Mask, MaskComponent, MaskOp, MaskShape, PathNode};
use lcc_geom::Point;
use serde_json::{Value, json};

use super::masks::{find, mask_id, mask_id_param, masks_edit, points};
use super::{CommandSpec, bad, bool_or, cmd, f64_or, has_active, index_opt, point};
use crate::{Result, Session};

/// How closely a lasso's anchors follow its trace, in normalized units, when the caller gives no `tolerance`.
pub const LASSO_TOLERANCE: f64 = 0.004;

/// A path shape from `mask.add` / `mask.addComponent` parameters: `nodes` ([{at, in?, out?}], as stored), or `points`
/// ([[x, y], …] corner anchors), or for `lasso` a freehand trace under `points`; Feather, Grow and Density.
pub(crate) fn path_shape(kind: &str, p: &Value) -> MaskShape {
    let nodes = if kind == "lasso" {
        from_lasso(&points(p, "points"), f64_or(p, "tolerance", LASSO_TOLERANCE))
    } else if let Some(v) = p.get("nodes").filter(|v| v.is_array()) {
        serde_json::from_value::<Vec<PathNode>>(v.clone()).unwrap_or_default().into_iter().take(MAX_PATH_NODES).collect()
    } else {
        points(p, "points").into_iter().take(MAX_PATH_NODES).map(PathNode::corner).collect()
    };
    MaskShape::Path { nodes, feather: f64_or(p, "feather", 0.0), grow: f64_or(p, "grow", 0.0), density: f64_or(p, "density", 100.0) }
}

fn empty_path() -> MaskShape {
    MaskShape::Path { nodes: Vec::new(), feather: 0.0, grow: 0.0, density: 100.0 }
}

/// An offset `[dx, dy]` under `key` (a handle), if given.
fn offset(p: &Value, key: &str) -> Option<Point> {
    point(p, key).filter(|q| q.x.is_finite() && q.y.is_finite())
}

/// The mask and Path component a path command works on, made when needed: mask `want` (none: a new one, holding
/// `adjust`), component `comp` (it must be a Path), else the mask's last Path, else a new Path combined by `op`.
/// Returns (mask index, component index).
fn target(
    masks: &mut Vec<Mask>,
    active: &mut Option<u32>,
    want: Option<u32>,
    comp: Option<usize>,
    op: MaskOp,
    new: (u32, lcc_develop::LocalAdjustments),
    c: &str,
) -> Result<(usize, usize)> {
    let i = match want {
        Some(mid) => find(masks, mid, c)?,
        None => {
            if masks.len() >= MAX_MASKS {
                return Err(bad(c, format!("a photo holds at most {MAX_MASKS} masks")));
            }
            let (id, adjust) = new;
            masks.push(Mask { id, name: format!("Mask {id}"), adjust, ..Default::default() });
            *active = Some(id);
            masks.len() - 1
        }
    };
    let m = masks.get_mut(i).ok_or_else(|| bad(c, "no such mask"))?;
    let k = match comp {
        Some(k) => match m.components.get(k) {
            Some(x) if matches!(x.shape, MaskShape::Path { .. }) => k,
            Some(_) => return Err(bad(c, format!("component {k} is not a Path"))),
            None => return Err(bad(c, format!("no component {k}"))),
        },
        None => match m.components.iter().rposition(|x| matches!(x.shape, MaskShape::Path { .. })) {
            Some(k) => k,
            None => {
                if m.components.len() >= MAX_MASK_COMPONENTS {
                    return Err(bad(c, format!("a mask holds at most {MAX_MASK_COMPONENTS} parts")));
                }
                // the first component of a mask always adds
                let op = if m.components.is_empty() { MaskOp::Add } else { op };
                m.components.push(MaskComponent { anchor: None, name: None, op, invert: false, shape: empty_path() });
                m.components.len() - 1
            }
        },
    };
    Ok((i, k))
}

fn nodes_of<'a>(masks: &'a mut [Mask], i: usize, k: usize, c: &str) -> Result<&'a mut Vec<PathNode>> {
    match masks.get_mut(i).and_then(|m| m.components.get_mut(k)).map(|x| &mut x.shape) {
        Some(MaskShape::Path { nodes, .. }) => Ok(nodes),
        _ => Err(bad(c, "not a Path component")),
    }
}

/// Run `f` on the anchors of the Path the parameters name (an existing mask's), as one undo step `label`.
fn edit_existing(s: &mut Session, p: &Value, c: &str, label: &str, f: impl FnOnce(&mut Vec<PathNode>) -> Result<Value>) -> Result<Value> {
    let mid = mask_id(p, s.active_mask, c)?;
    let comp = index_opt(p, "component", c)?;
    let mut extra = Value::Null;
    let mut out = masks_edit(s, c, label, |masks, _| {
        let i = find(masks, mid, c)?;
        let k = match comp {
            Some(k) => k,
            None => masks
                .get(i)
                .and_then(|m| m.components.iter().rposition(|x| matches!(x.shape, MaskShape::Path { .. })))
                .ok_or_else(|| bad(c, format!("mask {mid} has no Path")))?,
        };
        extra = f(nodes_of(masks, i, k, c)?)?;
        extra = json!({"component": k, "result": extra});
        Ok(())
    })?;
    if let (Some(o), Some(e)) = (out.as_object_mut(), extra.as_object()) {
        o.extend(e.clone());
    }
    Ok(out)
}

fn op_param(p: &Value, c: &str) -> Result<MaskOp> {
    serde_json::from_value(p.get("op").cloned().unwrap_or(json!("add"))).map_err(|e| bad(c, e.to_string()))
}

/// Where a new mask starts: its id and the next-mask settings (used up only when one is made).
fn new_mask(s: &mut Session, want: Option<u32>) -> (u32, lcc_develop::LocalAdjustments) {
    let next = s.next_mask_id_here();
    let exists = want.is_some_and(|m| s.active().and_then(|id| s.develop_of(id)).is_some_and(|d| d.masks.iter().any(|x| x.id == m)));
    let adjust = if exists { lcc_develop::LocalAdjustments::default() } else { super::mask_effects::new_mask_adjust(s, "path") };
    (next, adjust)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "mask.pathPoint",
            "Add Path Point",
            [],
            None,
            "{id?: maskId (none and none selected: a new mask), component?: index of a Path (none: the mask's last Path, else a new one), op?: add|subtract|intersect (a new Path component), at: [x,y] normalized, out?: [dx,dy] the leaving handle (a smooth anchor; `in` mirrors it unless given), in?: [dx,dy], insert?: n (put the anchor on the edge from anchor n to the next; none: after the last)} → {activeMask, component, index}",
            has_active,
            |s, p| {
                let c = "mask.pathPoint";
                let at = point(p, "at").filter(|q| q.x.is_finite() && q.y.is_finite()).ok_or_else(|| bad(c, "`at` must be [x, y]"))?;
                let node = match (offset(p, "out"), offset(p, "in")) {
                    (Some(o), Some(i)) => PathNode { at, h_in: i, h_out: o },
                    (Some(o), None) => PathNode::smooth(at, o),
                    (None, Some(i)) => PathNode { at, h_in: i, h_out: Point::default() },
                    (None, None) => PathNode::corner(at),
                };
                let insert = index_opt(p, "insert", c)?;
                let op = op_param(p, c)?;
                let want = mask_id_param(p, c)?.or(s.active_mask);
                let comp = index_opt(p, "component", c)?;
                let new = new_mask(s, want);
                let mut placed = (0, 0);
                let mut out = masks_edit(s, c, "Add Path Point", |masks, active| {
                    let (i, k) = target(masks, active, want, comp, op, new, c)?;
                    let nodes = nodes_of(masks, i, k, c)?;
                    if nodes.len() >= MAX_PATH_NODES {
                        return Err(bad(c, format!("a path holds at most {MAX_PATH_NODES} points")));
                    }
                    let at = match insert {
                        Some(e) if e < nodes.len() => e + 1,
                        Some(e) => return Err(bad(c, format!("no edge {e} (the path has {} points)", nodes.len()))),
                        None => nodes.len(),
                    };
                    nodes.insert(at, node);
                    placed = (k, at);
                    Ok(())
                })?;
                if let Some(o) = out.as_object_mut() {
                    o.insert("component".into(), json!(placed.0));
                    o.insert("index".into(), json!(placed.1));
                }
                Ok(out)
            }
        ),
        cmd!(
            "mask.pathMove",
            "Move Path Point",
            [],
            None,
            "{id?, component?, index, at?: [x,y] (the anchor, its handles moving with it), out?: [dx,dy], in?: [dx,dy] (a handle, offsets from the anchor), mirror?: bool (true: setting one handle sets the other opposite; default true when only one is given), corner?: bool (remove both handles)}",
            has_active,
            |s, p| {
                let c = "mask.pathMove";
                let idx = index_opt(p, "index", c)?.ok_or_else(|| bad(c, "missing `index`"))?;
                let at = point(p, "at").filter(|q| q.x.is_finite() && q.y.is_finite());
                let (o, i) = (offset(p, "out"), offset(p, "in"));
                let mirror = bool_or(p, "mirror", o.is_none() || i.is_none());
                let corner = bool_or(p, "corner", false);
                edit_existing(s, p, c, "Move Path Point", |nodes| {
                    let n = nodes.get_mut(idx).ok_or_else(|| bad(c, format!("no point {idx}")))?;
                    if let Some(a) = at {
                        n.at = a;
                    }
                    if corner {
                        n.h_in = Point::default();
                        n.h_out = Point::default();
                    }
                    match (o, i) {
                        (Some(o), Some(i)) if !mirror => (n.h_out, n.h_in) = (o, i),
                        (Some(o), _) if mirror => (n.h_out, n.h_in) = (o, Point::new(-o.x, -o.y)),
                        (None, Some(i)) if mirror => (n.h_in, n.h_out) = (i, Point::new(-i.x, -i.y)),
                        (Some(o), _) => n.h_out = o,
                        (None, Some(i)) => n.h_in = i,
                        (None, None) => {}
                    }
                    Ok(json!(idx))
                })
            }
        ),
        cmd!(
            "mask.pathRemovePoint",
            "Undo Path Point",
            [],
            None,
            "{id?, component?, index?: the anchor to remove (none: the last one placed)} → {activeMask, component, result: points left}",
            has_active,
            |s, p| {
                let c = "mask.pathRemovePoint";
                let idx = index_opt(p, "index", c)?;
                edit_existing(s, p, c, "Undo Path Point", |nodes| {
                    match idx {
                        Some(i) if i < nodes.len() => {
                            nodes.remove(i);
                        }
                        Some(i) => return Err(bad(c, format!("no point {i}"))),
                        None => {
                            nodes.pop().ok_or_else(|| bad(c, "the path has no points"))?;
                        }
                    }
                    Ok(json!(nodes.len()))
                })
            }
        ),
        cmd!(
            "mask.pathStraighten",
            "Straighten Path",
            [],
            None,
            "{id?, component?}: every curve made a straight edge (handles removed)",
            has_active,
            |s, p| {
                edit_existing(s, p, "mask.pathStraighten", "Straighten Path", |nodes| {
                    straighten(nodes);
                    Ok(Value::Null)
                })
            }
        ),
        cmd!(
            "mask.pathClear",
            "Clear Path",
            [],
            None,
            "{id?, component?}: remove every point (the Path stays, to draw again)",
            has_active,
            |s, p| {
                edit_existing(s, p, "mask.pathClear", "Clear Path", |nodes| {
                    nodes.clear();
                    Ok(Value::Null)
                })
            }
        ),
        cmd!(
            "mask.pathLasso",
            "Lasso Path",
            [],
            None,
            "{id?: maskId (none and none selected: a new mask), component?, op?: add|subtract|intersect (a new Path), points: [[x,y],…] the freehand trace (normalized), tolerance?: how closely the anchors follow it (normalized, 0.004)}: the trace becomes the Path's outline (smooth anchors; replaces what the Path had) → {activeMask, component, points}",
            has_active,
            |s, p| {
                let c = "mask.pathLasso";
                let trace = points(p, "points");
                let nodes = from_lasso(&trace, f64_or(p, "tolerance", LASSO_TOLERANCE));
                if nodes.is_empty() {
                    return Err(bad(c, "a lasso needs a trace of at least three distinct points"));
                }
                let op = op_param(p, c)?;
                let want = mask_id_param(p, c)?.or(s.active_mask);
                let comp = index_opt(p, "component", c)?;
                let new = new_mask(s, want);
                let mut placed = (0, nodes.len());
                let mut out = masks_edit(s, c, "Lasso", |masks, active| {
                    let (i, k) = target(masks, active, want, comp, op, new, c)?;
                    *nodes_of(masks, i, k, c)? = nodes;
                    placed.0 = k;
                    Ok(())
                })?;
                if let Some(o) = out.as_object_mut() {
                    o.insert("component".into(), json!(placed.0));
                    o.insert("points".into(), json!(placed.1));
                }
                Ok(out)
            }
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_parameters_make_a_path_of_corners_nodes_or_a_lasso() {
        let p = json!({"points": [[0.1, 0.1], [0.9, 0.1], [0.5, 0.9]], "feather": 20});
        let MaskShape::Path { nodes, feather, density, .. } = path_shape("path", &p) else { panic!("a path") };
        assert_eq!(nodes.len(), 3);
        assert_eq!((feather, density), (20.0, 100.0));
        let p = json!({"nodes": [{"at": {"x": 0.1, "y": 0.2}, "h_out": {"x": 0.1, "y": 0.0}}]});
        let MaskShape::Path { nodes, .. } = path_shape("path", &p) else { panic!("a path") };
        assert!(nodes[0].is_curved());
        let circle: Vec<[f64; 2]> =
            (0..100).map(|i| i as f64 / 100.0 * std::f64::consts::TAU).map(|a| [0.5 + 0.2 * a.cos(), 0.5 + 0.2 * a.sin()]).collect();
        let MaskShape::Path { nodes, .. } = path_shape("lasso", &json!({"points": circle})) else { panic!("a path") };
        assert!(nodes.len() >= 3);
        // hostile: not lists, not numbers
        let MaskShape::Path { nodes, .. } = path_shape("path", &json!({"nodes": "x", "points": [[1, "a"]]})) else { panic!("a path") };
        assert!(nodes.is_empty());
    }
}
