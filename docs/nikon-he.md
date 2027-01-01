# Nikon High Efficiency NEF

`crates/raw/src/vendor/nefhe.rs` decodes the verified 4-component Nikon HE / HE★ profile to 14-bit sensor samples (`white = 16383`, black from HE header). Files use TIFF compression `34713` starting with JPEG XS SOC/CAP markers without a Huffman linearization table. Crop, CFA, orientation, and metadata come from the existing NEF path. Unrecognized profiles return an unsupported error with embedded-preview fallback.

## Implementation and provenance

- **Primitives:** Original Rust container/profile adapter using MIT [`oxideav-jpegxs` 0.0.8](https://github.com/OxideAV/oxideav-jpegxs/tree/v0.0.8) entropy, 1D 5/3 wavelet, and Star-Tetrix primitives (default features off; pure Rust, no C/FFI/subprocess).
- **Inverse Star-Tetrix & parallelism:** Own row-parallel ISO/IEC 21122-1 Annex F implementation (`Ct = 0`, `Cf = 0`, `e1 = e2 = 0`), bit-exact against `oxideav-jpegxs`. Parallel across slices (each resetting vertical prediction) and the 4 component wavelets (~1 s → ~0.13 s on Z f HE).
- **Layout & lifting:** Band/packet layout, half-res component grids, slice predictor reset, and horizontal-before-vertical inverse lifting derived from headers and numerical checks (V-before-H caused 1-level diffs on ~3% of Z50 II sample). Nikon CDT adds 1 decomposition byte/component (component 2 bypasses wavelet); precincts hold 8 packets with long headers despite PIH `Lh=0`. Reverses component planes, reorders `Ya/Cb/Cr/Delta`, and reverses outputs to match sensor origin.
- **Nonlinear transfer:** Integer transfer + 3 header fields follow RdWing's rule ([LibRaw PR 826, 2026-09-11](https://github.com/LibRaw/LibRaw/pull/826)): fixed-point gain rounds half-up before squaring; biased input clamps to 16 bits. Unknown transform fields fail explicitly.
- **Clean-room oracle:** Reference sensor arrays from running [redlamp-libraw](https://github.com/pdcgomes/redlamp-libraw) (`b9fd8fc63c5e323595c32ae5cefe0098d0c3d178`) as an external black-box binary; its code was never read, translated, linked, or copied. No Adobe assets/SDKs used.
- **Bounds & safety:** Validates marker sizes, codestream length, IFD/picture dims, slice indices, weights, packet/precinct bounds, and EOC. Allocates 32-bit values capped at `min(MAX_PIXELS = 64M, MAX_SAMPLES)` (`MAX_SAMPLES`: `2^30` on 64-bit, `2^27` on web) and ≤ 64 samples per codestream byte. Header probe runs identical checks before decode.

## Verification

Exact sensor-sample match against independent reference:

| Input | Dimensions | Result |
|---|---:|---|
| CC0 raw.pixls.us Z50 II HE (7764) | 5600 × 3728 | 20,876,800/20,876,800 exact |
| CC0 raw.pixls.us Z50 II HE★ (7763) | 5600 × 3728 | 20,876,800/20,876,800 exact |
| Local private Z50 II HE★ | 5600 × 3728 | 20,876,800/20,876,800 exact |
| Fenny's public Z6 III HE★ ([post](https://discuss.pixls.us/t/beating-nikon-high-efficieny-nefs/59347), CC BY-SA 4.0) | 6064 × 4040 | 24,498,560/24,498,560 exact (also vs photographer's ADC 18 DNG) |

- Z6 III local comparison SHA-256s (neither committed):
  - Decoded u16 LE sensor array: `eb1546abec8a945d1dc5113083bd8e64d3cdecdcca1e9b476e63ac3aa487c384`
  - [NEF](https://discuss.pixls.us/uploads/short-url/pRJ75daXsaq4sXrfeu1nIvNqZYv.NEF): `4111fa11f86a4b3f595999ecf035078944a834ef4283df625b2bb0a968e78946`
  - [Reference DNG](https://discuss.pixls.us/uploads/short-url/1HYsrQs0bWnCHt3MSdAyYOEPR3X.dng): `42786ae1becd9bc9978ff029c53143ad8bc294d6de08cb8f2161e941c6553708`
- `nikon_he_corpus.rs` pins CC0 input & sensor hashes (skips if absent; `cargo xtask corpus` doesn't fetch these two):
  ```sh
  mkdir -p corpus/nikon-he
  curl -fL 'https://raw.pixls.us/getfile.php/7764/nice/Nikon%20-%20Z50_2%20-%208bit%20compressed%20%283:2%29.NEF' \
    -o corpus/nikon-he/Z50_2_3x2_HE_71c12d39.NEF
  curl -fL 'https://raw.pixls.us/getfile.php/7763/nice/Nikon%20-%20Z50_2%20-%208bit%20compressed%20%283:2%29.NEF' \
    -o corpus/nikon-he/Z50_2_3x2_HEstar_0add1dad.NEF
  cargo test -p lcc-raw --test nikon_he_corpus -- --nocapture
  ```
- Offline synthetic tests cover raw-GCLI packets, Bayer phases, partial 4-coeff groups, uneven splits, multi-slice, precinct padding, both endiannesses, black/white levels, transfer rounding/clipping, truncation, invalid headers, and fuzzing.
- Headless import/edit check passed (`previewOnly: null`, `render` source, +1 EV edit changes output).

## Remaining coverage

- Sensor decoding only (not colour/render parity with Lightroom).
- Current constraints: 14-bit, even width ≥ 64, height divisible by 4, 1 strip/precinct column, 5H/1V decomposition, verified vendor gains; no NEV video.
- `raw-parity.md` model-wide totals not re-measured; HE remains partial pending wider body/profile checks.
