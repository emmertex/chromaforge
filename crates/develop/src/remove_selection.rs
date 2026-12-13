//! Remove's own selection: the area a Remove spot works on. It lives on the spot, is made with Remove's own tools
//! (brush, Subject, Sky, Clothing, People, Object, Background, colour key), and is never a [`crate::Mask`]: it is not in
//! the mask list, and mask sync, copy and paste never see it.
//!
//! A selection is an ordered list of parts. Each part adds an area or subtracts one, and holds that area as a small
//! grid over the photo (normalized oriented coordinates, the same space as a spot's points), so later parts never
//! need the photo again. A brush part also keeps its stroke: the grid's cells are wider than a fine brush, so a
//! selection made with the brush alone is drawn from the strokes themselves.

use lcc_geom::Point;
use serde::{Deserialize, Serialize};

use crate::SegMask;
use crate::settings::capped;

/// Most parts one selection keeps (each is one undo step).
pub const MAX_SEL_PARTS: usize = 64;
/// Most points one brush stroke keeps.
pub const MAX_SEL_STROKE_POINTS: usize = 8192;

/// Whether a part joins its area to the selection or takes it out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SelOp {
    #[default]
    Add,
    Subtract,
}

/// One step of a selection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SelPart {
    pub op: SelOp,
    /// What made it: "Brush", "Subject", "Sky", "Clothing", "People", "Object", "Background" or "Colour key".
    pub label: String,
    /// The area: logits above 0 are inside.
    pub seg: SegMask,
    /// The stroke that painted a brush part (`None`: an area made another way, or saved before strokes were kept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke: Option<SelStroke>,
}

/// A brush stroke exactly as painted: discs of radius `size` (a fraction of the long edge) along the points.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SelStroke {
    #[serde(deserialize_with = "capped::<MAX_SEL_STROKE_POINTS, _, _>")]
    pub points: Vec<Point>,
    pub size: f64,
}

/// The selection of one Remove spot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoveSelection {
    #[serde(deserialize_with = "capped::<MAX_SEL_PARTS, _, _>")]
    pub parts: Vec<SelPart>,
}

impl RemoveSelection {
    pub const MAX_PARTS: usize = MAX_SEL_PARTS;
    /// Side of every part's grid.
    pub const SIDE: usize = 384;

    /// A part from the cells of a `SIDE × SIDE` grid that are inside.
    pub fn part(op: SelOp, label: &str, inside: &[bool]) -> SelPart {
        let logits: Vec<f32> = inside.iter().take(Self::SIDE * Self::SIDE).map(|v| if *v { 8.0 } else { -8.0 }).collect();
        SelPart { op, label: label.to_string(), seg: SegMask::from_logits(Self::SIDE, &logits), stroke: None }
    }

    /// Add a part; `false` when the selection already has [`Self::MAX_PARTS`].
    pub fn push(&mut self, part: SelPart) -> bool {
        if self.parts.len() >= Self::MAX_PARTS {
            return false;
        }
        self.parts.push(part);
        true
    }

    /// Take the last part back (one undo step of the selection).
    pub fn undo(&mut self) -> Option<SelPart> {
        self.parts.pop()
    }

    /// Whether nothing is selected (no parts).
    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// The selected cells of the `SIDE × SIDE` grid: the parts in order, each adding or subtracting its area.
    /// A damaged part (wrong side, bad data) is skipped.
    pub fn coverage(&self) -> Vec<bool> {
        let mut cov = vec![false; Self::SIDE * Self::SIDE];
        for part in &self.parts {
            if part.seg.side as usize != Self::SIDE {
                continue;
            }
            let Some(logits) = part.seg.logits() else { continue };
            for (c, l) in cov.iter_mut().zip(&logits) {
                if *l > 0.0 {
                    match part.op {
                        SelOp::Add => *c = true,
                        SelOp::Subtract => *c = false,
                    }
                }
            }
        }
        cov
    }

    /// Whether any cell is selected.
    pub fn any(&self) -> bool {
        self.coverage().iter().any(|v| *v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x0: usize, y0: usize, x1: usize, y1: usize) -> Vec<bool> {
        let n = RemoveSelection::SIDE;
        (0..n * n).map(|i| (x0..x1).contains(&(i % n)) && (y0..y1).contains(&(i / n))).collect()
    }

    #[test]
    fn parts_add_and_subtract_in_order() {
        let mut s = RemoveSelection::default();
        assert!(!s.any());
        assert!(s.push(RemoveSelection::part(SelOp::Add, "Brush", &square(10, 10, 100, 100))));
        let n = RemoveSelection::SIDE;
        assert!(s.coverage()[50 * n + 50]);
        assert!(s.push(RemoveSelection::part(SelOp::Subtract, "Brush", &square(40, 40, 60, 60))));
        assert!(!s.coverage()[50 * n + 50], "the subtracted cells are out");
        assert!(s.coverage()[20 * n + 20]);
        // a part added after the subtraction brings the cells back
        s.push(RemoveSelection::part(SelOp::Add, "Subject", &square(45, 45, 55, 55)));
        assert!(s.coverage()[50 * n + 50]);
        // undo goes one step at a time
        assert_eq!(s.undo().map(|p| p.label), Some("Subject".to_string()));
        assert!(!s.coverage()[50 * n + 50]);
    }

    #[test]
    fn a_damaged_part_is_skipped_and_the_cap_holds() {
        let mut s = RemoveSelection::default();
        s.parts.push(SelPart {
            op: SelOp::Add,
            label: "x".into(),
            seg: SegMask { side: RemoveSelection::SIDE as u32, data: "!!".into(), rect: None },
            stroke: None,
        });
        assert!(!s.any());
        for _ in 0..RemoveSelection::MAX_PARTS {
            s.parts.push(RemoveSelection::part(SelOp::Add, "Brush", &square(0, 0, 1, 1)));
        }
        s.parts.truncate(RemoveSelection::MAX_PARTS);
        assert!(!s.push(RemoveSelection::part(SelOp::Add, "Brush", &square(0, 0, 1, 1))));
    }
}
