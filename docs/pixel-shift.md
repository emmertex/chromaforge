# Pixel Shift Merge (Nikon)

Pre-demosaic raw mosaic merge into a 16-bit LinearRaw DNG. Default: **registered** (measures frame positions and reconstructs); **plain merge** uses camera's nominal pattern. Measured/enabled on **Nikon Z 8** (16-shot series, FX 3:2 and 1:1 image areas); 4-, 8-, and 32-shot modes and other bodies are refused by name until measured.

## Usage & Behaviour

- **UI:** Select all frames of 1 series → *Photo ▸ Photo Merge ▸ Pixel Shift* (registered) or *Pixel Shift, Plain Merge* (also grid context menu & command palette). Background activity row shows stage (reading frames, measuring positions, reconstructing, writing DNG); ✕ cancels cleanly leaving no file or photo.
- **Output & stacking:** Writes `<frame 01>-PixelShift.dng` (registered) or `<frame 01>-PixelShift-Plain.dng` (plain or registered-fell-back-to-plain), incrementing `-2.dng`, `-3.dng` if taken (never refuses or overwrites existing results). Imports, selects, and stacks newest-on-top over all frames. Opens with fresh-NEF defaults (dialog Auto Settings / Create Stack options unused; `merge::parse_dialog`). Each merge has its own `MergedAt` timestamp.
- **Validation (before decoding):** Refuses with reason naming offending selection position if: missing/duplicate frame, non-pixel-shift file, mixed shots/cameras/lenses/exposure/image sizes/image areas, missing comparable tag on one frame, unreadable counter/capture time, non-sequential or 2³²-wrapping counters, backwards or uneven capture times, or unsupported shot count.
- **Other merge prompts:** Choosing HDR/Panorama/HDR Panorama/Focus Stack with 1 complete series prompts to merge as Pixel Shift instead (*Pixel Shift* with defaults, *Continue with …*, *Cancel*).
- **Delete Merge Sources:** *Photo ▸ Photo Merge* / context menu / palette (`merge.deleteSources {id?}`). Moves frames except frame 01 to Recently Deleted (honours *Confirm before deleting*); leaves frame 01 + merged DNG(s) stacked; counts already-missing frames in message. Disabled on non-merges or when only frame 01 remains. Note: restoring deleted frames does not auto-restack (`remove_from_stacks_ops` clears stack membership).
- **Fallback:** If registration fails (no texture, too few tiles, no match, dead frame, worse hold-out error, or insufficient memory), falls back to plain merge with plain-language notice (`fallback: {reason, message}`).
- **High ISO hint:** From ISO 1600+, registered merge emits non-blocking hint suggesting plain merge may look cleaner (unmeasured between ISO 64 and 3200).
- **Command:** `merge.pixelShift {ids?, method=registered|plain, autoSettings=false, stack=true, outputDir?}` → returns `method`, `registration` (verdict, reason, gains, tiles), optional `fallback` (`reason`, `message`).
- **CLI:** `chromaforge-cli merge pixel-shift [--plain] [--output-dir DIR] FILES…` (fallback noted on stderr).

## Series Recognition (`crates/raw/src/pixel_shift.rs`)

No series ID exists in NEFs. Reads Nikon maker-note tags from first 512 KiB (re-reads whole file only if needed tag/IFD extends past 512 KiB; refuses > 1 GiB):
- `0x005e` byte 4: mode (`0`=lone, `1`=4, `2`=8, `3`=16, `4`=32 shots)
- `0x0056` byte 8: 1-based frame number
- `0x005e` byte 5: placement slot (equals frame number, except `17..=20` for frames 5..8 of 8-shot)
- `0x00a7`: exposure counter; `0x001b`: sensor window; `0x0045`: image area; `0x000c`: WB
- Ignored tags: `0x0034` (always 16, even on lone frames), `0x0054` (sensor shift ~0.1 px, unused).
- Capture times: uses `SubSecTimeOriginal` (digits truncated to 3 decimal places); if any frame lacks sub-seconds, adds 1 s tolerance (`Series::subsecond_times = false`). Spacing judged relative to series median interval (0.12 s+).
- Hostile-input guarantees: bounded date parsing, saturating time math, no counter wrap past 2³², mismatched slot/number clears frame number, bounded tag/IFD traversal (`crates/raw/tests/it/hostile_pixel_shift.rs`, `merged_dng.rs`; tunable via `LCC_FUZZ_ITERS`).

## Plain Merge (`crates/merge/src/pixelshift.rs`)

- 16 shots = 4 sets (1 px step within set, 0.5 px between sets). Fixed table maps each frame's R, G, B samples onto 2× sensor grid: R from 1 sample, B from 1 sample, G = `floor((g1 + g2) / 2)`. No interpolation or registration.
- Black/white levels preserved from camera (e.g. Z 8: 1008 / 16383). Streamed one frame at a time; peak RAM = merged image + 1 frame.
- **Frame repair (what a series repairs, and what it does not):** a frame of a series is repaired with the body's confirmed pixels only (`sensor.pixelFix`: the body's map, no statistical repair of the frame's own clear defects; `files::repair_for_series`). The outlier pass (`detail.nrOutliers`) is not run frame by frame either: the frames show one scene through a sensor that moves by whole photosites, so light that falls on a single photosite in one frame (a small speck, a glint) looks like a hot photosite there, and replacing it punches a hole into the merged speck. Instead every frame is looked at once before the merge (`MergeJob::scan_series_defects`, progress 0–10 %), and a photosite that is an outlier in at least three quarters of the frames (12 of 16, `files::series_defect_quorum`) is defective and is replaced by the median of its same-colour neighbours in every frame (`RawImage::replace_photosites`). A frame whose photo has the outlier pass off is neither looked at nor repaired by the result. With `CHROMAFORGE_PROFILE=1` the number of defective photosites and the histogram of how many frames each outlier photosite appeared in are printed. On the 16-shot Z 8 series measured, 0 to 5 photosites a series are defective (15 with the body's map off), against about 10 000 photosites per frame replaced before.
- Covers full active area; default crop = 2× frame crop (Z 8 FX: 16512×11008; 1:1: 11008×11008), computed from raw size/active area/crop tags.

## DNG Format & Provenance (`crates/raw/src/merge_provenance.rs`)

- **DNG:** 16-bit LinearRaw, 3 spp, tiled, lossless JPEG. Carries frame 01 make/model, fitted DNG colour tags, as-shot WB (Kelvin editable when camera matrices known, e.g. Z 8), exposure, capture time, lens data, Nikon distortion as `OpcodeList3` (lens correction starts **on** by default for DNGs with `OpcodeList3`), and `lcps` XMP packet. Previews/thumbnails bin 3 samples like NEFX (`crates/raw/src/binned.rs`).
- **Z 8 FX (16560×11040) packing benchmarks:** Lossless JPEG (used): 569 MB, 2.7 s write, 0.8 s decode; Deflate+pred: 750 MB, 2.5 s / 0.5 s; Uncompressed: 1097 MB, 4.2 s / 0.4 s.
- **Metadata:** Capture time (`DateTimeOriginal`, `SubSecTimeOriginal`, `OffsetTimeOriginal`, XMP), lens/exposure from frame 01; keywords = case-insensitive union of all frames' catalog keywords (hierarchy preserved); creator/rights/title/caption/IPTC/location/GPS from frame 01; rating/label/flag/edits not copied.
- **XMP Provenance (`lcps`, `<homepage>/ns/pixelshift/1.0/`):**
  - Core: `Engine` (1=plain, 2=registered), `ShotCount`, `Reference` (1), `Scale`, `SensorWidth/Height`, `WindowX/Y/Width/Height`, `Frames` (`Index`, `FileName`, `Captured`, `Counter`).
  - Additive registration attrs: `Method` (`registered`|`plain`), `MergedAt` (UTC), `GateVerdict` (`better`|`equal`|`worse`), `Reason` (`noTexture`|`tooFewTiles`|`noMatch`|`deadFrame`|`measuredWorse`|`memory`), `GainsApplied` (triggered at > 0.5% brightness σ), `Tiles`, `Models` (16 × 4 shift/rot/scale numbers, < 1 KB).
  - Catalog: `Photo.merge_sources` (format 19; `registration` added in format 22). Re-imported standalone DNGs restore `merge_sources` only if all listed frames exist in the same folder, are non-merges, match name/capture time, and pass maker-note + series validation; otherwise all remain unlinked.
- **Untrusted-input bounds & forward compat:** XMP packet ≤ 1 MiB; `ShotCount` ∈ {4,8,16,32}; `Scale` ∈ 1..=8; filenames ≤ 512 B; dates ≤ 64 B; sensor window within sensor. Unknown `Method`/`GateVerdict`/`Reason` → unknown/none; unknown `Engine` kept as number (missing/bad → 0); `Tiles` > 100,000 → 0; `Models` dropped whole if any entry is non-finite, > 1000 sites shift, or > 0.1 rot/scale.

## Differences vs NX Studio (16-shot Z 8, CA off)

- R and G bit-identical; B differs at rows ≡ 5 mod 12 where camera already stores smoothed low-noise values (we keep stored samples; NX modifies ~half by noise level).
- No CA correction. Registered merge corrects real tripod/handheld drift (measured 0.7–1.0 px horizontal set step even on steady tripods; up to several px on flexible tripods).

## Registration (`crates/merge/src/pixelshift_registered/`)

1. **Brightness:** Per-frame/channel gain estimated from means; if σ > 0.5%, green planes equalized before measurement; robust per-region gains applied during reconstruction.
2. **Positions:** ~180×180 px textured green tiles (≤ 2 per 2×2 cell of 16×12 grid). Iterative Lucas–Kanade (free gain + offset) against 15-frame reference; coarse start picks camera table vs phase correlation + wide stage. Unconverged tiles dropped; per-frame similarity model (shift, rotation, scale around centre) fitted.
3. **Hold-out gate:** Held-out tiles compare fitted model vs nominal table; requires ≥ 8 converged tiles and one-sided 95% test showing ≥ 1% lower error (*better* or *equal* → reconstruct; *worse* → plain merge).
4. **Reconstruction:** Local linear edge-steered kernel regression onto 2× grid (narrowest G kernel with enough samples; R/B smoothed ratios to G). Rows ≡ 5 mod 12 blue samples kept.
- **Cost (45 MP, 16-shot Z 8):** 55–95 s (24 threads) / 85–125 s (8 threads) + ~4 s DNG write; 2.6 GB peak RAM (holds all 16 frames; falls back to plain if insufficient memory).
- **Limitations:** Higher R/B noise at ISO 3200+ in some series; local subject motion follows plain placement; needs luminance texture in G; tested up to ~35 px drift; 4/8/32-shot and non-Z 8 bodies unsupported.

## Sources & References

Clean-room implementation from published papers + own measurements; no third-party raw/pixel-shift code consulted.
- Lucas & Kanade (1981); Baker & Matthews (IJCV 56(3), 2004); Kuglin & Hines (1975); Guizar-Sicairos et al. (Opt. Lett. 33(2), 2008); Takeda et al. (IEEE TIP 16(2), 2007); Wronski et al. (ACM TOG 38(4), 2019); Farsiu et al. (IEEE TIP 13(10), 2004; 15(1), 2006); Gunturk et al. (IEEE TIP 11(9), 2002); Keys (IEEE TASSP 29(6), 1981); Cooley & Tukey (1965); Student (1908).
- Crate dependency: `rustfft` (MIT/Apache-2.0, with `primal-check`, `strength_reduce`, `transpose`; listed in `NOTICE`).
