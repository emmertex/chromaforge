# Cable remover

> **Last updated:** 2026-12-10 · **Change:** minor (new feature: `crates/cable`, `spot.cableDetect`, `spot.cableSnap`, Cable spots)

Remove ▸ Special ▸ **Cable Remover**: one click finds wires/cables/cords, shows each as an editable selection, and
rebuilds the line from the photo's surroundings with its grain.

## How it works

- **Detection** (`crates/cable/src/detect.rs`): Hessian ridge detector on sqrt of linear luma at 3 scales (σ 0.9, 1.6,
  2.8); finds thin bright/dark lines of any colour. Non-maximum suppression across the line, hysteresis against a
  noise level measured on the photo, longest-path trace (branches/loops re-traced after removing the first path) → one
  polyline per cable, refined onto the ridge crest. Texture, grass, plain sky give nothing (candidates must be long,
  smooth, thin). A line shorter than 30 % of the long edge with ≥2 same-shade lines beside it is rigid structure
  (window bars, railing, blinds) and is left alone.
- **Snapping** (`snap.rs`): a stroke near a cable becomes the least-cost path through the ridge response in a corridor
  around the stroke, centred on the cable with its measured width (as detection). A stroke not along a line stays as
  drawn.
- **Fill** (`fill.rs`): hole = the cable's dabs. Tone from a membrane (smooth interpolation of edge pixels, sqrt
  domain); grain from donor patches 5-24 px away with the closest low-pass tone, so sky noise/bokeh continues over the
  line. Pixels outside the hole never change. A stroke may stop partway along a cable: the fill solves a little past
  each end so the remaining part does not bleed into the removed part.
- **Spots**: every cable is a `Cable` spot (dabs along the line, thin radius, no source); moves, resizes, deletes,
  undoes like any spot; applied on the CPU in `crates/pipeline/src/spots.rs` (`fill_cable`). Old catalogs load
  unchanged; mode stored as `"cable"`.

No model/weights: nothing to license or download.

Remove panel: **Special ▸ Cable Remover** runs detection; **Special ▸ Cable Brush** makes the brush snap (a stroke
along a cable calls `spot.cableSnap` and becomes a Cable spot).

## Commands

| id | what |
| --- | --- |
| `spot.cableDetect` | `{point?, minLength?}` find the cables (or the one nearest `point`), add each as a Cable spot; one undo step → `{found, lengths, size}` |
| `spot.cableSnap` | `{points, radius?}` snap a brushed stroke onto the line it follows and add it as a Cable spot → `{index, snapped}` |

Detection runs on a render of the photo as it looks now (≤2560 px long edge).

## Limits

Missed: cables fainter than the noise, hidden behind other lines, or thinner than 1 px at working size; a stroke
(`spot.cableSnap`) still removes them. A trained network for these is a separate decision.
