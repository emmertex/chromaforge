# Sensor defects: hot, dead and stuck pixels, and sensor dust

> **Last updated:** 2026-12-07 · **Change:** body maps track sensor window origin; unified photo map gate (`LR-PIX-MAP`, `LR-DUST-AUTO`)

## Hot, Dead, and Stuck Pixels

**On by default for raw photos** (`sensor.pixelFix` / *Edit ▸ Detail ▸ Sensor ▸ Fix Hot and Dead Pixels*, stored in settings + `lc:settings` XMP). Every decode corrects confirmed body-map pixels + clear per-photo outliers via median of nearest same-colour mosaic neighbours (per-channel on linear DNGs; 8 neighbours on monochrome).

### Per-Photo Detection (`crates/raw/src/defects.rs`)

Operates on `normalized()` black-subtracted values (`0`=black, `1`=white) against up to 8 nearest same-colour neighbours:

| Kind | Photo correction threshold | Map learning threshold |
|---|---|---|
| **Hot** | `> max(12σ, 0.35 × neighbour_median, 0.02)` above brightest neighbour | `> max(7σ, 0.25 × neighbour_median, 0.008)` |
| **Stuck** | Hot at clip level while neighbours `< 0.6` (no median term) | Same |
| **Dead** | Neighbours `median > 0.08`, sample `< 0.15 × median` | `median > 0.05`, sample `< 0.25 × median` |

- `σ`: per-colour MAD along rows (strides visit every CFA phase), raised on textured neighbours.
- **Guards:** Isolation (8 adjacent samples vs 3–4 px background rejects stars/glints; adjacent pairs allowed); Context (rejects if another outlier ≥ 1/3 strength lies within 16 px); Cap (> 20,000 candidates for correction or > 50,000 for learning aborts both).

### Camera Body Maps (`crates/engine/src/sensor_maps.rs`)

- **Body key:** Serial number, fallback `file:XX` (first 2 chars of filename after leading `_`). Also records model, raw size, and sensor origin (`lcc_raw::sensor_window` on Nikon crop modes).
- **Origin rules (`Place::Unplaced` / `BodyMap::refusal`):**
  - `WindowRead::NotStated` and legacy v1 maps match by size alone.
  - `DoesNotMatchTheActiveArea` or `Unparsed` → `unplacedFrame` (never uses or learns map).
  - Unplaced map adopts origin of first counted photo; subsequent different origins refuse with `otherPlace`. Dust uses separate `dustOrigin` with identical rules. Clearing/rebuilding pixels resets origin.
- **Unified entry points:** `sensor_maps::PhotoSensor` + `fixes_for_photo`, `learn_pixels_from`, `learn_dark_frame` return typed outcomes (`counted`, `alreadyCounted`, or refused: `threeSamples`, `otherSize`, `otherPlace`, `unplacedFrame`, `tooManyCandidates`).
- **Repair vs raw consumers:**
  - **Repair (`files::repair_decoded`):** `load_bytes_now` (learns + repairs), `decode_repaired` (AI Denoise; cache key `MosaicRepair` / `sensor_maps::preview_key` re-renders on newly confirmed pixels), `files::repair_for_merge` (HDR/Pano/Focus/SR/RawDetails; `RawOptions::learn = false`, repairs only). Uses `raw_decoder::decode_with`.
  - **Pixel Shift** frames: `files::repair_for_series` (the body's map only) plus the photosites that are outliers in most of the series' frames (`MergeJob::scan_series_defects`, `docs/pixel-shift.md`); no per-frame statistical repair or outlier pass.
  - **Unrepaired:** `camera.pixelMap.*`, `photo.pixelDefects`, DNG export/`photo.convertToDng`, calibration/profiling (`camera_profiles::Pool::add`, chart/flat-field/vignetting/colourfit).
- **Learning & expiry:** Candidate confirmed after **3 photos across 3 distinct 5-min periods**. Unconfirmed one-offs drop after 300 photos. Confirmed pixels expire after `max(150, 20 × hits)` misses inside their observed exposure/ISO range.
- **Storage:** `<config>/sensor-maps/<body>.json` (`CHROMAFORGE_SENSOR_MAPS` overrides). Corrupt files renamed `.bad`.
- **Commands:** `camera.pixelMap.status {body?|"all", list?}`, `camera.pixelMap.rebuild {body?, ids?, clear?, wait?}` (background, oldest-first write order), `camera.pixelMap.learn`, `camera.pixelMap.clear {body}`, `photo.pixelDefects {id?}`.
- **Repair defaults:** `LoadOptions::fresh_raw` = `LoadOptions::default` = `MosaicRepair::default` = `MergeJob::default_repair` (both repair + outlier pass on); `lcc_raw::defects::MergeRepair::default` omits body map (`tests_repair_defaults`).

### Dark Frames (`crates/raw/src/darkframe.rs`)

- `camera.pixelMap.calibrate {paths, body?}`: adds confirmed pixels (never expire by misses; cleared only by `clear`). Same 3-sample/size/origin checks (mismatch → skipped with reason).
- Dark validation: median within `0.01` of black level and ≤ 1% samples > `0.03` across all channels.
- Saved as `<config>/sensor-maps/dark-frames/<body>-<time>-iso<N>.json` (version 1 `DarkFrame`: `make`, `model`, `serial`, `sensor`, `active`, `cfa`, `iso`, `exposure`, `captured`, `range`, `offset [r,g,b]`, `noise [r,g,b]`, `rowNoise`, `columnNoise`, `hot [{x,y,s,kind,level}]` above `offset + max(10σ, 0.004)`, `stuck` ≥ 0.97, 3 px inside active area).

## Sensor Dust

**Remove Dust** (Remove panel / `spot.findDust`):
1. Renders uncropped ≈1600 px image without prior auto-dust spots; `crates/pipeline/src/dust.rs` detects soft round darkenings on smooth areas.
2. Re-checks body dust map spots for capture time/aperture on smooth areas (2-hit spots must confirm on this photo).
3. Creates **Even Out** spot (flat-field division preserving texture; 2.8σ radius) tagged *auto dust*, or **Heal** if Even Out residual > 3× Heal residual.
4. One undo step/photo; moving/resizing a spot converts it to manual. Overlay colours: **amber** (known body dust), **yellow** (this photo only).

### Body Dust Maps

- Coordinates in `0..1` uncropped, unrotated **sensor coordinates** (`Frame::out_to_source` inverts flips/lens/perspective). Maps prior to 2026-12-04 lacking `dustFrame: 1` are flagged `stale` (kept untouched, unused until `camera.dustMap.rebuild`/`clear`).
- Confirmed after **3 photos across ≥ 2 distinct 5-min periods** in a time window. 3 misses on smooth/bright testable shots at aperture ≥ widest seen closes window (±1 h coverage around sightings, or open-ended after last window).
- Aperture scaling per 1/3-stop f-number (`radius ∝ √(N_ref / N)`).
- Commands: `camera.dustMap.rebuild {body?, ids?, wait?}`, `camera.dustMap.learn`, `camera.dustMap.status {body?, list?}`, `camera.dustMap.clear {body}`.
- **Remove dust on import** (Settings ▸ Import): off by default.

## Limits & Costs

- Raw hot-pixel detection: ~0.1–0.3 s on 45 MP decode (~1.2 s base). Sharp stars on AA-less sensors can become 1-off candidates (won't confirm across scenes).
- Dust detection skips very dark or heavily textured regions.
