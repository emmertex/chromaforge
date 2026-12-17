# Fujifilm compressed RAF

Pure-Rust decoder for uncompressed, lossless compressed, and lossy compressed RAF sensor data (import, previews, develop, CLI, web, export). Pre-existing preview-only imports require **Photo → Reload from Disk** to re-decode (retains edits). Uses guarded per-file JPEG colour/tone fit + relative WB + bundled pooled profiles (X-H2S, X-T4), falling back to neutral matrix if both fail ([camera-preview-colour.md](camera-preview-colour.md#fujifilm-raf)).

## Format & Implementation

- **`crates/raw/src/vendor/raf.rs`:** Reads RAF header, raw TIFF IFD, crop, CFA, black level, WB. Compression byte at offset 108 (big-endian): `0` uncompressed, `2` lossless, `3` lossy (must read header field, not strip bytes `0x5349`).
- **`crates/raw/src/vendor/rafc.rs`:**
  - 16-byte `IS` header: mode, sensor type (Bayer/X-Trans), bit depth, dims, padded width, 768 px stripe width, stripe count, 6-row group count (validated against TIFF dims/CFA).
  - Big-endian 16-byte-padded stripe size table (+ 16-byte-padded per-group quantizer byte table for lossy).
  - Each 6-row group splits into 3 R, 6 G, 3 B vectors (Bayer: 384 samples; X-Trans: 512 slots with uncoded interpolation slots). Last stripe padding decoded for predictor state, then discarded.
  - Pairs alternate R/G and G/B; even columns lead odd by 7; context uses 2 prior lines + prior edge values.
  - Adaptive Rice coding: unary prefix + context bits + bounded escape; 3 pair phases × even/odd stats; 81 signed gradient contexts folded to 41 states.
  - Lossy: per-group quantizer scales error range/step; low-gradient sites keep finer precision (0/1/2) with 5 folded contexts/precision surviving main-quantizer resets; main context stats reset on quantizer change with initial sum `max(2, (range + 32) / 64)` (16 breaks heavily quantized files).
- **Concurrency & safety:** Rayon parallel stripe decode. Entropy reader buffers up to 64 bits and counts unary zeros in one step (property-tested against bit-by-bit). Bounds-checked headers/offsets/entropy; header-only probe validates tables/stripes without decoding. Unknown modes, container/stream mode mismatches, and non-supported compressed X-Trans CFAs error cleanly.
- Older uncompressed SuperCCD FinePix without raw IFD decode via `raf_superccd.rs` ([raw-parity.md](raw-parity.md)); S200/S205 EXR upright layout supported via `decode_upright`.

## Verification

Bit-exact against `rawpy 0.27.1` (`raw_image` black-box oracle; not a product/test dep; no Adobe/external decoder source used):
- **24 real files, 13 bodies:** Supplied X-H2S (`DSCF4192`–`4194`), X-T4 (`_DSF2355`–`2358`), CC0 X-Trans (X-T2, X-T20, X-T4, X-H2, X-T5, X-M5, X-T50, X-E5), CC0 Bayer (GFX 50S 14b, GFX 100 14/16b, GFX100S 16b lossless/lossy, GFX100RF 16b lossy).
- 17 CC0 hashes pinned in [raf-corpus.sha256](raf-corpus.sha256): `cargo xtask corpus --download` && `cargo test -p lcc-raw corpus_fujifilm_compressed_samples -- --nocapture` (verifies SHA-256 + sensor sums; skips absent files).
- Synthetic tests: 12/14/16-bit Bayer/X-Trans (real 12-bit unverified), partial final stripes, quantizer switches, escapes, truncated/corrupt streams, overflowing strides, mode/CFA mismatches.
- **Release decode timings:** ~0.16–0.24 s (24–40 MP X-Trans), 0.29 s (50 MP Bayer), 0.5–0.6 s (100 MP Bayer). Buffered prefix counting gave 13–17% speedup on M2 8-core (min of 5): X-T2 178→152 ms, X-S10 265→226 ms, X-E5 442→385 ms, X-H2 448→378 ms, GFX 50S 522→435 ms, GFX 100 762→644 ms (bit-identical).
- CLI 1600 px JPEG exports of X-H2S/X-T4 samples: 0.58–0.76 s incl. startup.

## Sources

- [Fabian's prose description](https://capnfabs.net/posts/fuji-raf-compression-algorithm/) (algorithm concepts; code not consulted), [ExifTool FujiFilm tags](https://exiftool.org/TagNames/FujiFilm.html), [Fujifilm compression docs](https://digitalcamera-support-en.fujifilm.com/digitalcameraengpcdetail?aid=000008311&wd=compressed+raw), [raw.pixls.us](https://raw.pixls.us/), [rawpy `raw_image`](https://letmaik.github.io/rawpy/api/rawpy.RawPy.html).
