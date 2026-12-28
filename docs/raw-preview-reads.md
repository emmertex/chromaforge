# Reading a raw's preview without reading the raw

Unedited raw thumbnails and loupe stand-ins read only the embedded JPEG bytes instead of the whole file (e.g. 5.86 MB of 59.28 MB / 9.9% on `DSCF9492.RAF`: ~10 s → 0.96 s over Wi-Fi GVFS/SMB). `CHROMAFORGE_PROFILE=1` logs byte counts and route (`header` vs `plan`).

## Header & Sparse Plan Routes

1. **Prefix (`PREVIEW_PREFIX` = 4 KiB):** `read_prefix` reads the first 4 KiB.
2. **Header route (Fuji RAF):** Reads big-endian `u32` offset (byte 84) and length (byte 88). If extent > 4 KiB, re-reads prefix once to exact extent (`lcc_raw::bounded_preview` clamps to `b.len()`). `embedded_preview_from_range` verifies JPEG SOI and trims at last EOI.
3. **Sparse plan route (`lcc_raw::sparse::preview_plan`):** Used for formats with pointers outside the header (CR3 JPEG track, TIFF/IFD raws: CR2, ARW, DNG, RW2, 3FR).
   - Allocates file-length buffer, fills only planned byte ranges (other pages stay zero/untouched; memory gate still counts file size).
   - Reads `PreviewRead::adobe_rgb` for containers declaring Adobe RGB (#1440, e.g. Sony α1 8 MB JPEG in 70 MB ARW).
   - Falls back to whole-file read (`preview_window` returns `None`) if: format unplannable (NRW/ORF/PEF/ERF/MEF probe samples; CRW/MRW/X3F scan), plan exceeds **60%** of file, EXIF orientation requires full file when JPEG lacks orientation, truncated/lying pointers, or JPEG decode fails.
   - **NEF:** its *header* probe reads sensor samples (masked columns), so a header plan reads it whole; a preview plan does not run that probe and reads everything but the sensor strip. On 300 Z 8 NEFs (lossless and High Efficiency): 3.9 MB read on average instead of 32–53 MB, pixels identical to the whole-file path at 192, 512, 2560 px and full size.
4. **Smallest covering JPEG (`lcc_raw::embedded_preview_covering`):** Loupe stand-in and grid thumbnail (`embedded_preview_srgb`) pick smallest embedded JPEG with long edge ≥ requested size (fallback: largest), matching largest JPEG's aspect ratio within 1% and same component count (excludes letterboxed thumbs and ProRAW grey masks). Editing sources (`load_embedded_preview`) and camera-look fit always use largest JPEG.

**Corpus benchmark (`cargo test -p lcc-raw --release --test sparse_corpus -- --nocapture`, 111 CC0 raws):**
- 52 files take `plan` (median **7.8%**, range 0.9–27.7%: RW2 3.3%, RWL 4.1%, ARW 7.5%, CR3 8.4%, DNG 9.7%, CR2 14.3%).
- 21 RAFs take `header` (median 4.5%).
- 38 read whole (NEF/NRW/ORF/PEF/SRW, or plan > 60%; Adobe RGB files now take `plan` since #1440). Measured before NEF previews took `plan`.
- Every corpus file asserts byte-identical preview vs whole-file when skipped bytes are filled with `0x00` and `0xFF`.

## Final Grid Thumbnails from Embedded JPEG

Unedited raws (`has_import_look`) keep the 512 px embedded JPEG as their final grid thumbnail instead of decoding sensor data:
- `Session::embedded_thumb_is_final(photo)` + `grid::skips_the_real_render(embedded_is_final, from_embedded)`.
- Cached renders, edited photos, and raws without/unreadable embedded JPEG still run `Session::quick_thumb_job`'s fallback raw decode (#1448).
- Cache key includes settings hash, so any edit triggers normal background render.
- Measured on 149-RAF network folder: 12 idle previews read 26.9 MB and 0 raws decoded vs 638 MB previously; cold loupe delay reduced from 174 s behind thumbnail queue.
- Full raw decode path (`fs_pair_loader`) remains separate.

## Tests

- `crates/raw/src/preview.rs`: header range vs `embedded_preview`, clamped/padded/lying pointers, `a_stand_in_takes_the_smallest_covering_jpeg_of_the_same_shape`.
- `crates/engine/src/files.rs`: RAF & DNG quick vs whole-file pixel identity, non-raw rejection, orientation fallback, Adobe RGB vs sRGB, `preview_loading_plans_the_smallest_covering_jpeg`.
- `crates/raw/tests/it/sparse_corpus.rs`: `preview_plan` vs `0x00`/`0xFF`-padded buffers across full corpus.
- `crates/engine/tests/it/preview_read.rs` (`#[ignore]`): `LC_PREVIEW_RAW=/path/to/file.RAF cargo test --release -p lcc-engine --test it preview_read:: -- --ignored --nocapture`.
