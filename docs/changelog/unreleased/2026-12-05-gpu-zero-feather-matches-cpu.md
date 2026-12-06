## Fixes

- **GPU smoothstep follows the CPU's rule:** the kernels' `sstep` was the unguarded formula (0/0 where the two edges meet, an unspecified result for a NaN) while the CPU's `lcc_raster::smoothstep` steps at the edge, gives the falling curve for descending edges and passes a NaN position through. Every kernel now calls the one guarded `sstep` (the spot kernel's own copy and the WGSL builtin are gone), and a test runs it against the CPU function at meeting, descending, NaN and infinite edges. The CPU function's documentation now states its NaN answers.
