# Base curve files

A **base curve** replaces a raw photo's base tone (camera look tone or generic raw curve). Distinct from Tone Curve (post-base-tone display edits). Shown in Profile ▸ Base curve (always in Alchemy; hidden in Default/Witchcraft unless photo already sets one). JPEGs/TIFFs ignore it.

## File placement & resolution

- Folder: `<config>/base-curves` (`%APPDATA%\Chromaforge\base-curves` or `<exe>\ChromaforgeData\base-curves` portable) or `CHROMAFORGE_BASE_CURVES`.
- Filename `<name>.json` → photo stores id `base:<name>`. Named `Linear.json` / `Soft shoulder.json` overrides bundled curve.
- Ignored with warning if >1 MB, invalid, or unsupported newer version. The picker's **Refresh** rescans the folder and says in a message how many files were not used and why (the first three reasons). The picker lists the first 200 curves and ends with `N more…`; its filter box (from nine curves) searches all of them. Missing file keeps id, warns in UI/export, falls back to default base tone, and resumes when restored.
- File content is hashed into photo settings hash (replacing file refreshes previews).

## Bundled curves

Installed before disk folder:
1. **Linear**: `[[0, 0], [1, 1]]`, `linear` interpolation, input `gain = 1`.
2. **Soft shoulder**: Naka–Rushton `S(u) = u^n / (u^n + 1)`, `y(v) = S(G·v) / S(G·V)` with `n = 1.5, G = 4.5, V = 3`. Input `gain = 1/V`, `extension = "rolloff"`, no `channel_share`, 33 knots `x = (i/32)^2` (`i=0..32`, `x = v/V`), `monotone-cubic`. Values: `y(0.02)=0.027, y(0.18)=0.43, y(0.6)=0.83, y(0.9)=0.91, y(1)=0.92, y(2)=0.98`.

## Schema (v1 & v2)

v1 files remain readable; v2 adds `natural-cubic-spline`, `encode`, `decode`, `channel_share`, `colour_map`. Limits: 1 MB/file, 8 curves, 256 points/curve, 8 `apply` steps, no external refs. Unknown fields ignored.

```json
{
  "format": "base-curve",
  "version": 2,
  "name": "free text",
  "camera": "optional camera model",
  "input":  { "encoding": "linear", "gain": 0.9, "white": 1.0 },
  "output": { "encoding": "display-linear" },
  "extension": "clamp",
  "curves": {
    "a": { "interpolation": "natural-cubic-spline", "points": [[0, 0], [0.1, 0.3], [0.5, 0.75], [1, 1]] }
  },
  "apply": [
    { "op": "curve", "curve": "a", "on": "luminance" },
    { "op": "encode", "kind": "power-segment", "gamma": 2.2, "offset": 0.08 },
    { "op": "decode", "kind": "power-toe", "gamma": 1.8, "knee": 0.008 }
  ],
  "notes": {}
}
```

| Field | Spec |
|---|---|
| `format`, `version` | `"base-curve"`, `1` or `2` (higher rejected) |
| `camera` | Optional; selector sorts matching camera first (ignores case/spaces/punct; make optional prefix); ignored in render |
| `input` | `encoding: "linear"`, `gain > 0`, `white > 0` (defaults 1); `x = gain · v / white` (`gain < 1` leaves headroom) |
| `output` | `encoding: "display-linear"` (1 = SDR white) |
| `extension` | Above `x=1`: `clamp` (default), `linear` (last slope), `rolloff` (exponential approach to 1 at last slope) |
| `channel_share` | v2, `0..=1` (default 0): blends `(1-s)·ratio_result + s·per_channel_Rec709_result` before highlight clip (neg Rec.709 clamped to 0 in per-channel branch) |
| `colour_map` | v2 post-tone OkLab grid: `hues` (3..36 evenly spaced from 0°), `lightness` (2..8 ascending in `0..1`), `chroma` (1..4 ascending in `>0..0.5`), `gain` (`0.5..1.5`) and `hue_shift` (`±30°`) arrays `[chroma × lightness × hues]`. Trilinear interp (hue wraps, L/C clamp); fades out below chroma `0.008` (full at `0.035`); preserves OkLab `L` |
| `curves` | 1..8 named (`[A-Za-z0-9_-]`, ≤32 chars); 2..256 `[x, y]` points, `x` strictly increasing `0..1`, `y` non-decreasing `0..1` |
| `apply` | 1..8 chained ops |

### Interpolations & ops

- **Interpolations**: `linear`, `monotone-cubic` (Fritsch–Carlson), `natural-cubic-spline` (v2, C2 natural ends, clamped `0..1`, not guaranteed monotone).
- `curve`: `on: "luminance"` (color follows by linear ratio) or `"each-channel"` (loaded & flagged unsupported in current renderer; falls back to default base tone with warning).
- `mix`: weighted mean of `a` and `b` by `t` (loaded & flagged unsupported in current renderer).
- `encode` (`power-segment`, v2): `gamma` in `(1, 4]`, `offset` in `[0, 1]` and `< gamma - 1`. Above `knee = (offset / ((1+offset)·(1 - 1/gamma)))^gamma`: `(1+offset)·x^(1/gamma) - offset`; linear below with matching value/slope `(1+offset)/gamma · knee^(1/gamma - 1)`.
- `decode` (`power-toe`, v2): `gamma` in `[1, 4]`, `knee` in `[0, 1)`. `e^gamma` for `e >= knee`, `knee^(gamma - 1) · e` below.
- Supported `apply` chains (`curve` on `luminance`, `encode`, `decode`) compose into a single 1D tone LUT (zero per-pixel overhead).

## Pipeline context

- `v` = scene-linear Rec.2020 luminance in tone-map stage (after WB, color model, baseline exposure, Exposure, Highlights/Shadows, Clarity, Dehaze, local tone), divided by `SourceInfo::white_scale` (neutral sensor-white = `1.0`; recomputed from original for smart previews when needed).
- A `BaselineExposure` is part of the color model's gain, so it does not move the curve's input (sensor white stays `x = 1`). Exception: a linear (demosaiced) DNG whose samples were scaled down so the white-balanced white fits, with `BaselineExposure` compensating. There sensor white lies below the file's white level and that exposure only restores the data's scale, so it stays in `x`. Told by tags (`lcc_raw::color::data_scale_ev`): three samples, no mosaic, `BaselineExposure` = log2 of the largest white-balance multiplier relative to green (±0.001 EV). Highlights rebuilt above sensor white keep their headroom (`x > 1`). The scaling in such files can still differ from the camera raw's by up to about 0.1 EV, which no tag states.
- Replaces camera look's tone & chroma curves; camera color model (matrix, hue/sat tables) still runs.
- Clipped highlights reconstruct above sensor white (`x >= 1` when `gain < 1`).
- Contrast, Whites, Blacks act post-transfer; HDR headroom lifts highlights above curve (≤1.5 EV matches SDR); Brightness, Levels, Tone Curve follow as normal.
