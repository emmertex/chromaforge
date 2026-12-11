# CPU fast guided-filter memory

`local::guided_fast` computes blurred coefficients on the reduced grid and samples them on the fly during `a * p + b`, preserving the raster resizer's weights, boundary normalization, horizontal-then-vertical accumulation order, and actual reduced/full ratios on odd dimensions. Each 32-row active band caches 4 coefficient row pairs and 1 bias row, reusing horizontal samples across adjacent output rows.

- Eliminates the two full-resolution coefficient planes and their resize intermediates on CPU only (retains the returned full-resolution base for tone mapping and spatial-plane cache).
- Unchanged: step-1 filter, Box reduction, Gaussian coefficients, V2 median input, process selection, Draft sigma cap, and GPU coefficient buffers.

## Reproduce (`dhat` Dev Example)

```sh
cargo build --release -p lcc-pipeline --example guided_memory
RAYON_NUM_THREADS=1 target/release/examples/guided_memory old 6000 4000 120 15
RAYON_NUM_THREADS=1 target/release/examples/guided_memory new 6000 4000 120 15
RAYON_NUM_THREADS=1 target/release/examples/guided_memory old 6000 4000 120 1 --heap
RAYON_NUM_THREADS=1 target/release/examples/guided_memory new 6000 4000 120 1 --heap
```

- Binary sits under `$CARGO_TARGET_DIR` if set. Args: `<old|new> <width> <height> <int_sigma> <iters> [--heap]`.
- Run timing without `--heap`; use `CHROMAFORGE_PROFILE=1` and `cargo xtask bench` for full-pipeline timings.

## Measurements (2026-10-16, macOS aarch64, Rust 1.96.0, release, 1 Rayon thread)

`dhat` requested heap bytes (not RSS); min wall ms over 15 unprofiled calls on a shared machine.

| Dimensions / sigma / step | Old peak B | New peak B | Old total alloc B | New total alloc B | Old / new wall ms |
|---|---:|---:|---:|---:|---:|
| 6000 × 4000 / 120 / 16 | 289,125,000 | 97,780,856 | 313,083,488 | 135,643,856 | 42.135 / 45.131 |
| 1601 × 1067 / 24 / 8 | 20,822,412 | 7,331,172 | 25,102,604 | 11,562,560 | 3.359 / 3.121 |

- 24 MP saves ~191 MB peak (`66%`). Output (`96,000,000 B`) is included in peak; input (`96,000,000 B`), app RGB images, log luminance, V2 median temporaries, and spatial caches are excluded. Extra Rayon threads hold concurrent band scratch.
- Regression tests verify exact match against materialized bilinear resizes across empty/1D/odd/even/multi-band images, flat/texture/edge/impulse inputs, small/full/reduced filters, and median bases.
