# High quality adjustment previews

Settings ▸ Performance ▸ **High quality adjustment previews** (pref `highQualityAdjustmentPreviews` in `ui.set`, default off; fork PR #426 by Kaan88) keeps Detail at settled render quality during slider drags, taking effect immediately even mid-drag.

## Behavior

- **Fit:** Same size, full-quality processing, and Lanczos display fit as settled view; histogram updates match release (`panels::edit::shown_histogram`, incl. HDR bins).
- **Zoomed (≥100%):** Native-resolution visible window + filter context per pane, reusing its stage cache across the drag.
- **Linked views:** Before/After, HDR view (float HDR display path throughout, fork PR #423), Compare/Reference zoomed panes, and the Secondary Display follow the setting. In HDR mode, Histogram renders a small live frame until release.
- **Unchanged:** **Preview size** pref, GPU texture limits, source availability, colour management, exports, undo history, coalescing (newest supersedes, stale frames discarded, previous image held until ready).
- **Off (default):** Uses `region::DragScale` adaptive drafts (≤60% W/H on CPU or slow drags, cheaper filters, no display fit).

## Automatic Fallback (`region::HqDrag`)

Prevents frozen sliders on heavy edits (many masks, AI denoise, CPU, 6K display):
1. Each drag starts at full quality; updates (render + presenting frame) are timed skipping the first (stage cache rebuild). Timed target is zoomed window if active, else whole frame.
2. Falls back for remainder of drag if **median > 100 ms** (<10 updates/s) or **any single update > 300 ms**.
3. While in fallback: moving renders adaptive drafts; holding still for **0.2 s** (mouse down) renders full quality; releasing renders full quality.
4. Sliders that fell back remember fallback on that photo for **30 s** (doubling up to **4 min** on consecutive slow retries; cleared if fast). Other sliders/photos time independently.
- **Inspection:** `ui.inspect` → `perf.adjustQuality`: `idle | full | draft | settled`.

## Measurements (2026-10-24 – 2026-10-25, RTX 4070 Ti SUPER DX12, 1600×1000 Fit, HDR off)

| File | Adaptive latency | HQ latency | Adaptive updates/s | HQ updates/s |
|---|---:|---:|---:|---:|
| CHDK DNG, 3264×2448 | 35 ms | 70 ms | 40.5 | 21.4 |
| JPEG, 3264×2448 | 35 ms | 70 ms | 40.6 | 21.1 |
| Sony ARW, 6000×4000 | 35 ms | 85 ms | 28.6 | 18.4 |

Last-update pixels matched release identically at Fit and 100%.

- **Subsequent optimizations (2026-10-24, same GPU, HDR display, 8 raws 24–102 MP, 60 Hz exposure drag):**
  - Byte-level `lcc_raster::resample::fit_rgba8` (~30 → ~7 ms @ 2560 px): HQ render `35 → 21 ms`, drag rate `27.7 → 46.5` updates/s (adaptive `60.4`), standalone update `~75 ms`.
  - GPU display fit (`lcc_gpu::try_render_fitted`, 3 raws): HQ render `21.9 → 4.9 ms`, drag rate `58.1` updates/s (adaptive `60.7`), standalone `~63 ms` (adaptive `35 ms`). HDR-mode views skip display fit.
  - Frame wait budget (`panels::detail::wait_budget`: `60%` for HQ vs `40%` for drafts): standalone update `48.7 → 41.6 ms` (half `~35 ms`), max UI frame `1.8 → 6.9 ms`.
  - Cached-stage 384 px HDR histogram (`pipeline::hdr_histogram` → `hdr_histogram_cached`): `~15 → ~8.5 ms`; HDR-off drag `30.9 → 49.5` updates/s, standalone `76.7 → 66.3 ms`.

## View Preview Cache & Zoom Prefetch

- Size-independent view cache stores level-sized renders. Settled GPU fits read back full image (~3 ms @ 2560 px); HQ drags skip this readback and cache drawn size until release (`RenderJob::drawn_view_cache`). GPU fit matches CPU within 1 LSB.
- Background original decode waits `1.5 s` idle after opening; 100 MP raws (GFX100S) may still wait on first zoom (`6.8 → 4.4 s` when prefetched).

## Tests

- `crates/ui-egui/src/tests_adjustment_quality.rs`: pref round-trip/default, live drag toggle, 4:3 & 3:2 @ 100–200% DPI, preview/texture limits, proofed CPU, all Before/After layouts, native windows vs tiles, HDR float output, histogram consistency on release (SDR & HDR), slow/fast fallback transitions.
- `region.rs` unit tests: `HqDrag` state machine & hostile clocks/timings.
