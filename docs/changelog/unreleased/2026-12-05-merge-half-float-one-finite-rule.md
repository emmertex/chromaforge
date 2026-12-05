## Merge

- **Merge half-float storage follows the shared finite rule:** minus infinity was stored as -65504 where every other stage makes it 0. One `lcc_raster::half_range_sample` (with `HALF_MAX`) now serves the merges and the DNG writers, and the merge DNG output's own rule (non-finite samples are black, since its scale comes from the finite peak) is written into the `lcc_codecs` table.
