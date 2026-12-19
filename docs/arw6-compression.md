# Sony ARW6 (Compressed RAW 2)

Pure-Rust decoder for Sony *Compressed* / *Compressed (HQ)* ARW (`Compression = 32766`, `SonyRawFileType = 6`, "ARW 6.0") from ILCE-7RM6 (A7R VI), shared across import, previews, editing, CLI, web, export. ILCE-7M5 (A7 V) uses same codec (unverified, no sample).

## Implementation

- `crates/raw/src/llvc.rs`: SMPTE RDD 34 (LLVC) core (bit reader, VLD, dequantizer, inverse 5/3 wavelet).
- `crates/raw/src/vendor/arw6.rs`: Sony container, geometry, color reconstruction; `arw.rs` dispatches Compression 32766.
- `crates/raw/src/vendor/arw6_curve.rs`: companding curve.
- `arw6_testenc.rs`: test-only synthetic tile encoder.

### Container

- Raw SubIFD: `Compression = 32766`, 14 bps, `BlackLevel = 512` x4 (`0x7310`), WB `0x7313`, crop `0x74c7`/`0x74c8` (FF: origin `12,8`, size `9984x6656`; APS-C: origin `16,10`, size `6528x4352`), CFA RGGB. Uses DNG `WhiteLevel` (`16383`), not Sony tag (`15360`).
- Single strip starts with tile table: `u32` count, `u32` 0, then per tile `(u64 offset_in_strip, u32 x, u32 y, u32 width, u32 height)`. Observed: FF = 4 tiles of `5008x3336` (HQ) or `5024`/`4992` wide (Compressed); APS-C (`6592x4372`) = 1 tile. Trailing bytes up to offset 512 (480 APS-C, 408 FF) ignored.
- Tile = 16-byte words:
  - Word 0: RDD 34 `Picture_info` (`HS = tile_w`, `VS = tile_h / 2`, `BBD = 16`, `NC = 3`, `NW = 3`, `NP = 1000000000b`; others → `Unsupported`).
  - Word 1: 5 `u24` group byte-sums; Word 2: 0; Words 3–7: group descriptors (`u8` count + `u24` stream sizes in words).
  - Groups from Word 8: `g0` = LL3 (3 streams), `g1`/`g2`/`g3` = level-3/2/1 bands (3 streams each), `g4` = green residual (1 stream).
- Stream: header word (`u16` index words, `u24` data words, 11 unused bytes), index table, data (word-padded). Index entry per TU: `A(16) X B(16) X` (`A`,`B` = half byte lengths; `X` = QI nibbles: 1 for `g0`/`g4`, 3 for `g1`–`g3` HL/LH/HH).
  - `halves = ceil((VS - 2 - s) / 8) + 1`, `TUs = ceil(halves / 2)` (105 and 137 for sample sizes). Half `n = 2*TU + h`, byte-aligned, contiguous.
  - Observed QIs (identical Compressed/HQ): L1 comp 0 `(1,1,2)`, comp 1–2 `(2,2,3)`; L2 `(0,0,1)`; L3 `(0,0,0)`; LL3 `0`; residual `2`.

### Entropy coding & dequantization

- Band line = RDD 34 §6.3 coefficient-set stream: `ceil(width / 4)` 4-coeff sets via DPT/ABS/SGN state machine, zero runs, `0^lim` end code; trailing values discarded. Lines in half are bit-contiguous; state resets per line.
- Black-box deviations from RDD 34:
  - `DPTs = 0` with `DPT = 0`: `"0"` code = zero set and enters `DPTs = 1`.
  - Run code `V` = `V - 1` additional zero sets before post-run `"0^n 1"` depth code.
- Dequantization (replaces RDD 34 shift): `recon(q) = sign(q) * (((2|q| + 1) << (QI - 1)) - (|q| & 1))`, `recon(0) = 0`, `QI = 0` → `q`.
- LL3 lines: DPCM running sum along line; 2048 base (12-bit unsigned) on comp 0 (green mean) only; chroma starts at 0.
- Invariant: `budget - 8 < consumed <= budget` on every half (verified across all 8 files; violated → reject).

### Frame geometry

- Tile holds three `W/2 x H/2` planes (`M` green mean, `c1`, `c2` chroma) + `W/2 x H/2` residual (`g4`). 3-level 5/3 inverse wavelet (vertical then horizontal), whole-sample symmetric extension, integer arithmetic. Tiles independent.
- TU grid & lifting phases anchored to full sensor: `s = (lines in g4 half 0) - 2` (read while `>= 8` bits remain, max 8 lines): `s = 0` (FF), `s = 3` (APS-C, sensor row offset 573 ≡ 5 mod 8). Half `n` covers plane rows `8n - 6 + s .. 8n + 1 + s` (clipped). Lifting phases: FF `(0,1,1)`, APS-C `(1,0,0)`. Half order: HL1, LH1, HH1, HL2, LH2, HH2, LL3, HL3, LH3, HH3, then 8 `g4` residual rows.

### Color reconstruction

12-bit code units, row `j`, col `x` (`x ± 1` clamped at edges):
- `G1[j][x] = M[j][x] - ((res[j-1][x] + res[j-1][x+1] + res[j][x] + res[j][x+1] + 4) >> 3)` (`res[-1] := res[0]`).
- `G2[j][x] = ((G1[j][x-1] + G1[j][x] + G1[j+1][x-1] + G1[j+1][x]) >> 2) + res[j][x]` (unclipped `G1`; last row uses `G1[j]`).
- `R = 2*c1 + ((clamp(G1,0,4095) + clamp(G2,0,4095)) >> 1)`, `B = 2*c2 + (same)` (negative green treated as 0).
- Clamp all codes `0..4095`. 2×2 cell: `R(0,0), G1(0,1), G2(1,0), B(1,1)`.

### Output companding curve

- Single monotone PWL curve in `2 × 14-bit` DN (`black = 1024`, `white = 32766` = `2 × WhiteLevel(16383)`; missing white level defaults to `32766`). Not stored in file; derived from CC0 lossless/ARW6 pairs.
- Knots `(c_k, u_k)`, `k = 0..306`: `u_k = 128*k`; `c_k = u_k` for `k <= 11` (identity ≤ 1408); `c_k = 356.89 + 655.646 ln(k - 6)` for `k >= 12` (`c = -2824.32 + 655.646 ln(u - 768)`). `F(code)` = linear interp of `u` over `c`, `floor(x + 0.5)`.
- Samples: `F(1408)=1408`, `F(1536)=1542`, `F(2048)=2457`, `F(3000)=7979`, `F(3500)=16227`, `F(3977)=32767`, `F(4095)=39077`. Codes >3977 exceed white and clip normally.
- `arw6_curve.rs` builds 4096-entry LUT lazily; unit test pins table sum and position-weighted sum.

#### Measurement & validation of curve

- Dataset: 7 of 8 CC0 RawDB ILCE-7RM6 Compressed/HQ files paired with lossless (LJ92) siblings (`APSC_land RAW-C` excluded: 1/500s vs 1/1000s, brightness ratio 1.37). Local patch registration via rank transform + NCC (handheld shifts median 3–102 green cells).
- Block-pair robust fit vs quantile CDF matching: blocks give `A=655.88, B=766.9, C=-2826.5`; fixing `B=768` changes curve ≤0.08% (`A=655.646, C=-2824.32`).
- Cluster bootstrap 95% CI (40 replicates) / max subset deviation: `1408–1536`: `-0.42..+0.35%` (`-1.6..+2.0` codes, max dev `0.75%`); `2048–2560`: `-0.55..+0.57%` (`0.78%`); `3840–3977`: `-0.88..+0.59%` (`0.97%`); `3977–4095` (extrapolated): `-0.91..+0.62%` (`-4.0..+5.9` codes, `1.03%`).
- Structure evidence: knots every `128 u` (0.021 RMS slope error on codes 1380–2200 vs 0.037/0.041/0.068 for 126/64/smooth log); log spacing χ²/dof = 0.90; knee at `k=12` (log at `u=1408` gives `c=1413`); Compressed/HQ/4 CFA/APS-C/FF agree within 0.8%, flat vs radius ±0.5%.
- Scale: slope `1.000 ± 0.01` below 1408; flat clipped Compressed areas sit at `3977 ± 1`; HQ clips at `3996–4095` (~16.8k–19.5k DN).
- IFD checks: `0x7010`/`0x7011` zero, `0x7032`/`0x7035`/`0x7037` mode-invariant lens corrections, `0x9050`/`0x94xx`/XORed `SR2SubIFD`/`0x7250`/post-tile-table bytes contain no curve.
- Black-box check vs LibRaw curve (checked post-freeze, no tuning): identical ≤1422, within `-1.0%..+0.25%` of `(val - black)`, max diff `+75` (`0.2%`) at 4093.

## Verification & corpus

- Black-box oracle: LibRaw master `d1f0dd95` (`unprocessed_raw`, 16-bit, source unread). Rust decoder matched Phase 0 reference sums and oracle 12-bit codes on all 8 CC0 files + 9 private A7R VI HQ photos (0 mismatches in 66.8 MP each). Geometry aligns at offset 0 vs embedded JPEG at `DefaultCropOrigin`.
- **LibRaw APS-C bug**: LibRaw assumes `s=0`, shifting APS-C output up 6 sensor rows with bad top/bottom rows. Comparison: our row `y+6` == LibRaw row `y` for `12 <= y < h - 24`.
- **12 CC0 files** (`https://rawdb.dnglab.org/api/sets/Sony/ILCE-7RM6`, uploaded 2026-08-29):
  - Pinned in `RAW_SAMPLES` (`xtask/src/main.rs`, `cargo xtask corpus --download`): `arw6-sony-ilce7rm6-apsc-land-hq.arw` (`b60a7e752d2a8102ccbe6eebcfdbf533c6b0f2545739090873e9e8eb32cc0637`, 29,720,576 B) and `arw6-sony-ilce7rm6-ff-land-c.arw` (`d900d6cbe838be864269ad54de4a33fcac7eb3a3d4f91009739f770b8f85a23b`, 63,844,352 B).
  - Manual download (`curl -L -o corpus/raw/<file> https://rawdb.dnglab.org/api/download/Sony/ILCE-7RM6/<source>`):
    - `arw6-sony-ilce7rm6-apsc-land-c.arw` (`1c803304...9bed62198b`, 30,900,224 B)
    - `arw6-sony-ilce7rm6-apsc-port-hq.arw` (`0b6d7825...b2c516d7a1c1cb`, 28,758,016 B)
    - `arw6-sony-ilce7rm6-apsc-port-c.arw` (`c41674a4...8e93bc543ecfd4`, 29,044,736 B)
    - `arw6-sony-ilce7rm6-ff-land-hq.arw` (`559fa265...6193abb172c`, 63,451,136 B)
    - `arw6-sony-ilce7rm6-ff-port-hq.arw` (`81c70963...e977ece9e266d`, 62,640,128 B)
    - `arw6-sony-ilce7rm6-ff-port-c.arw` (`f4448485...074d7c50fd`, 63,168,512 B)
    - `arw-sony-ilce7rm6-apsc-land-lossless.arw` (`7aaf0b39...4693ec09fbc`, 44,167,168 B)
    - `arw-sony-ilce7rm6-apsc-port-lossless.arw` (`0f011933...2128c55f366`, 43,692,032 B)
    - `arw-sony-ilce7rm6-ff-land-lossless.arw` (`5cb3c870...041bcfd2d6201`, 100,851,712 B)
    - `arw-sony-ilce7rm6-ff-port-lossless.arw` (`b1a4026a...27d3b069691`, 100,884,480 B)
- Tests: `cargo test -p lcc-raw corpus_sony -- --nocapture` + unconditional synthetic round-trips, RDD 34 worked example, dequantizer, hostile/truncated input.

## Gaps / not covered

- **12-bit Compressed (`BitsPerSample 12`)**: supported since 2026-11-24 if picture header matches (`BBD=16, NC=3, NW=3, NP=1000000000b, HS/VS`); `WhiteLevel <= 4095` scales black/white tags `×4`; synthetic-tested only (no public file).
- **ILCE-7M5**, plane widths not multiple of 8, first-half shifts other than 0/3: unverified on real files.
- **Peak RSS**: FF decode ~896 MB (`6.7×` 134 MB output vs 249 MB lossless). Follow-up: dequantize straight into bands, place tiles incrementally.
- **Sources**: SMPTE RDD 34:2015 (`https://pub.smpte.org/latest/rdd34/rdd34-2015.pdf`), black-box LibRaw `d1f0dd95`, embedded JPEGs. (LibRaw `sony_arw6.cpp` `4d9bd21a` LGPL-2.1/CDDL read only as reference for 12-bit header gating.)

## Timings (release, 4 CPUs)

- 2026-10-10 (`lcc_raw::decode` only): FF HQ `0.45 s`, FF C `0.51 s`, APS-C HQ `0.35 s`, APS-C C `0.34 s` (<1.0 s budget).
- 2026-10-12 (row-slice vertical lifting, `leading_zeros` for `0^n 1`, parallel row color recon): FF HQ `0.56→0.46 s`, FF C `0.54→0.38 s`, APS-C HQ `0.34→0.23 s`, APS-C C `0.35→0.24 s`.
- 2026-10-13 (Ryzen 7 9800X3D, 4-CPU cgroup; parallel stream halves, parallel vertical/horizontal in-place lifting with reused scratch): FF HQ `0.60→0.48 s` (CPU `1.14→0.87 s`), FF C `0.62→0.48 s` (CPU `1.14→0.89 s`), APS-C HQ `0.34→0.23 s` (CPU `0.50→0.40 s`), APS-C C `0.31→0.24 s` (CPU `0.51→0.42 s`).
