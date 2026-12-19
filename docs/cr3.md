# Canon CR3 decoding

Pure-Rust decoder (`crates/raw/src/vendor/crx.rs`, `cr3.rs`) shared by desktop, CLI, WASM. Sources: public prose & patents cited in `crx.rs` (no external/OS decoder).

## Container & metadata behavior

- Reads CRX Bayer track, `CMP1`, `CDI1`/`IAD1`, timed `CTMD` maker notes. Never substitutes Dual Pixel delta tracks.
- **Fallback**: decode errors, corrupt files, or unsupported variants fall back to embedded JPEG with warning. HEVC-only HDR-PQ previews are recognized (not decoded; starts from median Canon RF tone `CANON_TONE_KNOTS`).
- **EOS R6 Mark III (`ColorData` v66)**: WB at word 105, black level at word 383 (matches masked columns: 512 low ISO, 2047–2048 high ISO); word 661 (14351/13995) is not clip point (data runs to 16383 → white level derived from data).
- **In-camera aspect ratio (`AspectInfo` `0x009a`)**: sets default crop inside recommended crop when valid (SX70 HS, 250D, G5 X II, M6 II, M50).
- **EOS R5 Mark II APS-C crop (5376×3574)**: active area includes dark cols 132..~256 and ends ~130 cols short; if recommended crop (5088×3392) lies outside stated active area, recommended crop becomes valid area (`raw.pixls.us` 7883/7884).

## Variant contract (`crates/raw/tests/it/cr3_variants.rs`)

Both `probe_info` and full decode enforce identical gates and exact `RawError::Unsupported` strings:

| Variant | Status | Gate | Rejection string |
|---|---|---|---|
| `0x100`, 4 planes, enc 0, levels 0 (lossless) or 3 (C-RAW, H-tiles; V/grid synthetic-tested) | Supported | `supports()` | — |
| `0x100` partial subbands (`RowQuant`, row quant 4–44) & empty subbands | Supported (synth) | `RowQuant` | Outside 4–44: `Canon CRX quantization value {value}` |
| `0x200` 14-bit 3-level C-RAW, adaptive QP map (even/odd height, QP 131–175) | Supported | `supports()`, `qp_map()` | — |
| `0x200` multi-tile & adaptive LF gains | Supported (synth) | `qp_cell()`, `adaptive_step()` | — |
| Version ≠ `0x100`/`0x200`, or levels ≠ 0/3 | Rejected | `supports()` | `Canon CRX version {version:#x}, encoding {encoding}, {planes} planes, {levels} wavelet levels` |
| Bit depth outside 8–16 (`CMP1` allows 1–16) | Rejected | `supports()` | `Canon CRX {bits}-bit samples` |
| `0x200` not 14-bit C-RAW | Rejected | `supports()` | `Canon CRX version 0x200 requires a 14-bit Bayer C-RAW image` |
| Extended `CMP1` median bit depth (type-3 burst) | Rejected | `supports()` | `Canon CRX extended median-bit-depth header` |
| Rounded-plane or unexpected plane flags | Rejected | `validate_planes()` | `Canon CRX plane coding flags` |
| Partial flag on `0x200` subband | Rejected | `validate_planes()` | `Canon CRX partial subband with adaptive quantization` |
| Uniform quant outside 4–44 / QP outside 131–175 | Rejected | `quant_step()` / `qp_map()` | `Canon CRX quantization value {value}` / `Canon CRX adaptive QP value {value}` |
| `ff11`/`ff12`/`ff13` in `0x100` | Rejected | `layout()` | `Canon CRX ff11/ff12/ff13 marker family` |
| Wrong marker length (8B for `ff01–03`/`ff12`, 16B for `ff11`/`ff13`) | Rejected | `layout()` | `Canon CRX marker {marker:#x} header length {size}` |
| `0x200` bad tile header (magic, reserved, empty QP map, pad >7) | Rejected | `layout()` | `Canon CRX adaptive quantization tile header` |
| `0x200` band header nonzero reserved | Rejected | `layout()` | `Canon CRX adaptive subband reserved field` |
| Track ≠ 4 planes or encoding ≠ 0 | Rejected | `cr3.rs decode()` | `Canon CR3 encoding {encoding} with {planes} planes` |

Invalid `CMP1` descriptor (0 dim, tile > image, bps outside 1–16, planes outside 1–4, 0 header size) → `Corrupt` (`CR3 raw track has an invalid CMP1 descriptor`). Note: `qp_cell()` uses LibRaw's column add-on rule for vertical `0x200` tiles (untested on real files).

## Technical codec details

- **C-RAW highlight overshoot**: quantization near clipped highlights can overshoot `16383` (up to +36 in 17 CC0 files); clamped to `CMP1` bit depth (lossless overshoot remains `Corrupt`).
- **Right-neighbor tile band width (#899)**: in tiles with a right neighbor, vertical high-pass bands of L1/L2 low-pass columns (bands 8 & 5) encode 1 extra column when even-width (unused by synthesis); band 2 and single-tile files do not extend.
- **`0x200` QP map coding (R5 Mark II / R8)**: first symbol = 32-bit BE literal (pred 0); subsequent symbols = Rice-coded with 23-zero escape + `1` + 8-bit symbol (ITU-T T.87 layout without `-1` offset). Fixed 16-zero misparse on R5 II maps jumping up to 12 at `k=0` (`RENDER_CACHE_VERSION = 43`).
- **Odd plane/QP heights**: R5 II odd Bayer heights (2825, 1787) synthesize normally; odd QP height (R7: 1183 QP rows) applies last QP row solo (checked on paired R7 RAW/C-RAW, within 0.1% mean at ISO 6400).
- **Memory safety**: full sensor buffer allocated only after plane 0 decodes; plane buffers grow row-by-row.

## White level extension (`crates/raw/src/saturation.rs`)

`ColorData` white level often sits below actual sensor saturation (e.g. RP `14558` vs `16383`; R100 ISO 640 `10439` vs `13300–13700`). When `≥1/100,000` samples and `≥64` samples exceed stated level, `RawImage::extend_white_to_saturation` scans 1/128-range bins for lowest-channel pile-up edge (or bit-depth top if reached without plateau), folds delta into baseline exposure, and records `ColorData::white_extension_ev` so `camera_preview.rs` still excludes samples ≥ stated level (#2053).

## Corpus verification (`crates/raw/tests/it/cr3_corpus.rs`)

Sensor FNV-1a (`u16` LE) pinned against black-box DNGLab 0.8.0 observations (15 files) + app's own decode (R5 Mark II 7881–7884); all 110 CC0 `raw.pixls.us` CR3s (31 folders) decode from sensor data (`canon_cr3_bodies_decode_like_the_camera_jpeg` pins 1 file per body in `RAW_SAMPLES`).

| File | Input SHA-256 | Sensor FNV-1a |
|---|---|---|
| Canon M50 RAW (4657) | `1ba9ad6b51b315b88820eb0fe5fd7f52bc136ba37b1a5ca76825ebfe25b18058` | `62261f0ba81cfcd2` |
| Canon M50 C-RAW (2663) | `15384b775867ec4c42b11882837f1e368cedc0561832ffab271221e6bb80be4c` | `9aacbfe66f505e1b` |
| Canon R100 RAW (7896) | `6d83217d58a5e6d2dabcf470430e91a16676b60531c025b81fa7453fc74b0521` | `cbe5299ab9c52630` |
| Canon R100 C-RAW (7897) | `0b66842b2fe00329ebc05fe8ab9357ddbbe1a0a2d2e69a2893102de7fdf5c942` | `341c706b37c38bbf` |
| Canon R8 RAW (6585) | `7d5c6dbb11ff7e6ee58715d90a20f5d801e8b103f4711ff6ea329ceafcef254c` | `63c1c6d8d1eb2312` |
| Canon R8 C-RAW (6587) | `df33cf394573645ce03dea1b2e9f0b5cc2b7734e9e3391ee7114151414cf2812` | `f836a663a795a375` |
| Canon RP RAW (4674) | `dcbd0f6f9929de2e2331b0fd10a9d01e7cfd04c5a5e4038456de1647d714cdf2` | `5cb0f46404b8b663` |
| Canon RP C-RAW (4672) | `bd3270610593d37ff8a399908bb9406a4e32f9151d55bf19ac1cf8f10d787b46` | `f48df06ca1d67382` |
| Canon RP RAW 1.6× (4673) | `7d4ba45dc9264d598336133593c677b09774bcdf13b602ee770e72415a652a16` | `46808a9de3b3dcc7` |
| Canon RP C-RAW 1.6× (4671) | `4a859ab137f792aedaf3416b0aad1497ebaab02052a49453902e226699154aa7` | `39a60c4efed4e1f4` |
| Canon R6 RAW private 1 | `7a8967ff68a21e076a3bd658fbdd2089c8b8285de0396da70feb5eb3ce8bfadf` | `00b01d2b9179a8cb` |
| Canon R6 RAW private 2 | `b8c26ebc480985f0bc7bf7c2cba33976e57e5bd4de148e171d49707fb613572e` | `f6636c02e7116eac` |
| Canon R6 RAW private 3 | `56a7b5e5131522e716c2d82ac38a4a2e132270c8508d6ff250ac702f4aa471af` | `d0062a8b5d5c5d35` |
| Canon R6 RAW private 4 | `bb9c4ab3da862029ef807ebc8e64ed77c08087586b3127dd58cf49c16a1e8af3` | `0a4c3b71b3a6efa4` |
| Canon R6 RAW private 5 | `0fe2f4c3a5695516056a295c87a35696939bae6f09b9d21137b93a601f41f8b1` | `e9450c7637487a3c` |
| Canon R5 II RAW (7881) | `d6e6aa3b493ea8936dff0efb0cc17c87471437e7317bce37c8c82ba08b9cab7b` | `ff716fb30248496f` |
| Canon R5 II C-RAW (7882) | `b3c08a5c7a97299dfd58896a12b939e7b43ec78682761812524825e6e5d087be` | `af32b45357b534e5` |
| Canon R5 II crop RAW (7883) | `9f88c0ff012924193b7f4497559d133dfe626766d600b5d67689156721739ead` | `31cf630afe868958` |
| Canon R5 II crop C-RAW (7884) | `6a597497776a6abbfab8fcf12d0086ac7a3f8afea2879d61accf6bbf48d357d7` | `4721605b20339332` |

`RENDER_CACHE_VERSION = 13` for initial CR3 JPEG-fit thumbnails.
