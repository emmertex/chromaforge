# Cable remover

> **Last updated:** 2026-12-10 · **Change:** minor (new feature: `crates/cable`, `spot.cableDetect`, `spot.cableSnap`, Cable spots)

Remove ▸ Special ▸ **Cable Remover** finds the wires, cables and cords in a photo with one click, shows each as an
editable selection, and rebuilds the line from the photo's own surroundings with the photo's grain.

## How it works

- **Detection** (`crates/cable/src/detect.rs`): a Hessian ridge detector on the square root of linear luma at three
  scales (σ 0.9, 1.6, 2.8) finds thin bright or dark lines of any colour. Non-maximum suppression across the line,
  hysteresis against a noise level measured on the photo, and a longest-path trace (branches and loops are traced
  again after removing the first path) give one polyline per cable, refined onto the crest of the ridge. Texture,
  grass and plain sky give nothing: a candidate has to be long, smooth and thin.
- **Snapping** (`snap.rs`): a brushed stroke near a cable becomes the least-cost path through the ridge response in a
  corridor around the stroke. A stroke that is not along a line stays as drawn.
- **Fill** (`fill.rs`): the hole is the cable's dabs. The tone comes from a membrane (a smooth interpolation of the
  edge pixels, in a square-root domain); the grain comes from donor patches 5–24 px away whose low-pass tone is closest,
  so sky noise or bokeh texture continues over the line. Pixels outside the hole never change.
- **Spots**: every cable is a `Cable` spot (dabs along the line, thin radius, no source). It moves, resizes, deletes and
  undoes like any other spot; the pipeline applies it on the CPU in `crates/pipeline/src/spots.rs` (`fill_cable`).
  Old catalogs load unchanged; the mode is stored as `"cable"`.

No model and no weights are involved, so there is nothing to license or download.

In the Remove panel, **Special ▸ Cable Remover** runs the detection; **Special ▸ Cable Brush** makes the brush snap: a stroke along a
cable calls `spot.cableSnap` and becomes a Cable spot.

## Commands

| id | what |
| --- | --- |
| `spot.cableDetect` | `{point?, minLength?}` find the cables (or the one nearest `point`), add each as a Cable spot; one undo step → `{found, lengths, size}` |
| `spot.cableSnap` | `{points, radius?}` snap a brushed stroke onto the line it follows and add it as a Cable spot → `{index, snapped}` |

Detection runs on a render of the photo as it looks now, at most 2560 px on the long edge.

## Limits

Cables fainter than the noise, hidden behind other lines, or thinner than a pixel at the working size are missed; a
stroke along them (`spot.cableSnap`) still removes them. A trained network for those cases is a separate decision.
