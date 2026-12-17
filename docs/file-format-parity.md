# File format parity

> **Last updated:** 2026-12-01 · **Target:** Adobe Lightroom Classic 15.5 / Lightroom 9.6
> **Change:** patch (TIFF EXIF write; OpenEXR omitted-metadata warning; lossless HDR JXL PQ signal); minor (OpenEXR scene-linear export, plan 7.5; HDR gain map AVIF/JXL `hdrMode: gainMap`; AVIF import; Render to DNG; lossy DNG export; HEIC/HEIF/AVIF container metadata, #693)

Non-raw formats read/written by Lightroom vs. Chromaforge (camera raw formats: [raw-parity.md](raw-parity.md)).

**Measurement sources:**
- Target: Lightroom 9.6 `Info.plist` (`CFBundleDocumentTypes`: `mcat`, `xmp`, bundles, `jpg`, `tif`, `dng`, `heic`, 27 raw extensions) + Lightroom Classic documented I/O.
- App: `crates/codecs/src/sniff.rs`, `crates/codecs/src/encode.rs`, `crates/engine/src/export.rs`, `crates/engine/src/import.rs`.

## Images (non-raw)

| Format | Target R | Target W | App R | App W | Notes / tests |
|---|---|---|---|---|---|
| JPEG | ✅ | ✅ | ✅ parallel decoder, ICC, EXIF orientation | ✅ quality, size limit, ICC, metadata; per-image Huffman (#1373) | `crates/codecs/src/jpeg.rs`, `jpeg_par.rs`, export tests |
| TIFF | ✅ 8/16/32b | ✅ 8/16b, LZW/ZIP | ✅ 1–64b int, 16–64b float, bilevel, CCITT fax, WhiteIsZero | ✅ 8/16b, 32b float linear, none/LZW/ZIP; ICC, XMP, EXIF (IFD0, Exif, GPS) | `crates/tiff`, `crates/codecs/src/tiff_codec.rs`, `tiff_exif.rs` |
| PNG | ✅ | ✅ | ✅ | ✅ | |
| PSD / PSB | ✅ max-compat composite | ✅ Classic PSD + edit-in | ✅ merged composite | ⬜ edit-in round trip writes 16-bit TIFF | `crates/codecs/src/psd.rs` |
| HEIC / HEIF | ✅ | ⬜ Classic / HDR only | ✅ all release builds (`crates/heif`, `heic-rs`); EXIF/XMP from container in all builds (`crates/meta/src/heif.rs`, #693) | ⬜ | `heif` feature enabled by packaging |
| AVIF | ✅ | ✅ HDR | ✅ native (`filmcraft-av1`, pure Rust): 8/10/12b, 4:2:0/4:2:2/4:4:4/mono, grids, nclx/ICC, PQ/HLG→linear, clap/irot/imir, container EXIF/XMP (`crates/meta/src/heif.rs`); alpha ignored, sequences unsupported; ⬜ web (refused) | ✅ 8/10b, PQ/HLG HDR, gain map (`hdrMode: gainMap`: SDR base + `tmap` derived + hidden gain map, libavif 1.2 layout) | `crates/codecs/src/avif.rs`, `avif_gainmap.rs`; exported EXIF reads back |
| JPEG XL | ✅ | ✅ | ✅ `jxl-oxide` incl. DNG 1.7 JXL tiles | ✅ lossy/lossless, 8/16b, PQ HDR (lossless too), gain map (`hdrMode: gainMap`: `jhgm` box, libjxl layout) (`jixel`, native only; ⬜ web) | `crates/engine/src/tests_export.rs` |
| WebP | ⬜ | ⬜ | ✅ | ✅ | beyond target |
| GIF, BMP | ⬜ | ⬜ | ✅ | ⬜ | beyond target |
| OpenEXR | ⬜ | ⬜ | ⬜ | ✅ scene-linear half/float, linear Rec. 2020 or ACEScg, `chromaticities` (`exr`, pure Rust); no metadata (warns per file) | beyond target; `crates/codecs/src/exr_encode.rs`, `crates/engine/src/export.rs` |
| DNG (from raw) | ✅ | ✅ incl. lossy, embedded orig | ✅ | ✅ uncompressed, LJ92, Deflate, lossy (JPEG tiles, optional long edge); ⬜ embedded original | `crates/raw/src/dngwrite.rs` |
| Render to DNG (15.5) | — | ✅ | — | ✅ `Photo ▸ File ▸ Render to DNG` (stacked) & "Rendered DNG" export (linear float DNG, edits baked) | `crates/raw/src/dngwrite.rs` (`write_rendered_dng`), `crates/engine/src/render_dng.rs` |
| Original + sidecar | — | ✅ | — | ✅ | |
| HDR gain map (ISO 21496-1) | ✅ | ✅ | ✅ JPEG read; AVIF/JXL show SDR base (`gainmap::read_avif`/`read_jxl` exist, unused on import) | ✅ JPEG always; AVIF/JXL with `hdrMode: gainMap` | `crates/codecs/src/gainmap.rs`, `avif_gainmap.rs`, `jxl_encode.rs` |
| PQ / HLG HDR | ✅ | ✅ AVIF, JXL, TIFF | — | 🟡 PQ AVIF, PQ JXL, float TIFF; no HLG | |
| Contact sheet / print PDF | — | ✅ Print (PDF/JPEG/printer) | — | 🟡 paginated contact-sheet PDF (Print module contact sheet layout, any Print paper, 150 ppi, sRGB, text captions) | `crates/engine/src/creations.rs` |
| Video (MP4, MOV, AVCHD…) | ✅ play, trim, edit | ✅ | 🟡 catalogued (kind, duration) | ⬜ | video gap |

- **Known AVIF gain-map `tmap` `colr` difference (open, 2026-11-25):** App writes linear-light alternate image in `tmap` `colr` box (matching what the gain map reconstructs); `avifenc` writes PQ. `libavif` 1.4.2 applies it cleanly; other viewers untested.

## Colour spaces and profiles

| Feature | Target | App |
|---|---|---|
| Export colour spaces | sRGB, Adobe RGB, Display P3, ProPhoto, Rec.2020, custom ICC | ✅ sRGB, Display P3, Adobe RGB-compatible, ProPhoto, Rec.2020 with gamut mapping (CPU/GPU), embedded ICC; ⬜ custom ICC output; AVIF sRGB only |
| Input ICC (JPEG/TIFF/PNG) | ✅ | ✅ matrix/TRC and LUT profiles (`moxcms`) |
| Soft proofing (printer profiles) | ✅ | 🟡 |

## Metadata, sidecars, presets and catalogs

| Format | Target | App | Notes |
|---|---|---|---|
| XMP sidecars (`crs:`, ratings, keywords, regions) | R / W | ✅ R / W (manual ⌘S & auto) | [xmp-interop.md](xmp-interop.md) |
| EXIF / IPTC / XMP embedded on export | ✅ | ✅ with metadata filters | `crates/meta` |
| Develop presets `.xmp` | ✅ | ✅ import (mapped settings) | |
| Legacy presets `.lrtemplate` | ✅ (converted) | ✅ import | |
| Camera/creative profiles (`.dcp`, `.xmp`) | ✅ | ⬜ deliberate (no Adobe formats); `.cube` LUT ✅ | |
| Lens profiles `.lcp` | ✅ | ⬜ deliberate | |
| Other apps' presets | — | ✅ Luminar `.lmp` / `.mplumpack`, `.zip` bundles | beyond target |
| Lightroom Classic `.lrcat` | native | 🟡 read-only import (pure-Rust SQLite incl. WAL): ratings, flags, labels, keywords, collections, virtual copies, supported develop | [lightroom-catalog-import.md](lightroom-catalog-import.md) |
| Lightroom cloud `.lrlibrary` | native | ⬜ | local cache format only |
| Write back `.lrcat` | native | ⬜ deliberate (one-way migration) | |
| Keyword lists (text) | I / E | ✅ | |
| GPX track logs | ✅ | ✅ | `crates/meta/src/gpx.rs` |
| Export/metadata presets, filename templates | ✅ `.lrtemplate` | ✅ own JSON | not interchangeable |
| Lightroom plug-ins (`.lrplugin`, `.lrdevplugin`) | ✅ | ⬜ | see [target-app-parity.md](target-app-parity.md) |

## Scores & History

| Part | Weight | Ready | Kind |
|---|---:|---:|---|
| Standard image import / export | 35% | ~85% | estimated |
| Sidecars, metadata, presets | 25% | ~85% | estimated |
| Lightroom catalog migration | 25% | ~50% | estimated |
| HDR, print, video output | 15% | ~35% | estimated |
| **Non-raw file formats** | 100% | **~70%** | estimated (raw ~50% in [raw-parity.md](raw-parity.md)) |

Remaining: **11–17 h** (HLG 3–5 h; catalog import depth 8–12 h).

| Date | Change | Summary |
|---|---|---|
| 2026-10-10 | major | Created from code and Lightroom `Info.plist` |
| 2026-10-10 | minor | JPEG XL export (#247): JXL write ✅ (native), PQ JXL HDR |
| 2026-10-12 | minor | Rendered DNG export; HEIC/AVIF container EXIF/XMP (#693); lossy DNG (`dngCompression: "lossy"`); PSD write (#953) accounted |
| 2026-10-13 | minor | `Render to DNG` command + export; AVIF import (`crates/codecs/src/avif.rs`, `filmcraft-av1`, native) |
| 2026-10-13 | patch | Per-image JPEG Huffman tables (#1373): 12–14% smaller at identical pixels |
| 2026-11-24 | minor | HDR gain map export for AVIF (`tmap`) and JXL (`jhgm`), `hdrMode: gainMap`; verified via `libavif` 1.4.2 (`avifdec`, `avifImageApplyGainMap`) & `libjxl` 0.13.0 (`jxlinfo`) |
| 2026-11-25 | minor | OpenEXR export (plan 7.5): scene-linear half/float, Rec. 2020 or ACEScg |
| 2026-12-01 | patch | TIFF export writes EXIF (IFD0, Exif, GPS); OpenEXR reports omitted metadata (FX-188); lossless HDR JXL signals PQ (FX-195) |
