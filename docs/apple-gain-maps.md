# Legacy Apple Gain-Map Reconstruction

`lcc_codecs::gainmap::apple` reconstructs HDR from an already-decoded SDR base and Apple's legacy 8-bit grayscale auxiliary gain map (`urn:com:apple:photo:2020:aux:hdrgainmap`). Not wired to import; container readers must still distinguish/validate ISO 21496-1 / Ultra HDR vs Apple maps.

## Mathematical Contract

- Formula: `base * (1 + (H - 1) * m^2.2)` per linear RGB channel (no offsets, base primaries preserved, no display-headroom adaptation).
- Spatial: base and map share rectangle/orientation; map `m` is bilinearly interpolated at aligned pixel centres (clamped at edges) **before** `^2.2`.
- Note: `2.2` is an empirical Core Image compatibility choice (Apple docs describe inverse Rec.709).
- **Headroom `H`:** Maker-note tag `33`/`48` pair (Apple piecewise stops → linear ratio, negative stops clamped to 0) wins over `HDRGainMapHeadroom`. Tag-only headroom is untested against Core Image.
- **Validation:** Rejects partial pairs, non-finite metadata, missing headroom, `H` outside `1..=65536`, and malformed buffers before mutating base. Preserves finite negative RGB values.

## macOS Core Image Comparison

Requires macOS 15+ and Xcode CLI tools:

```sh
swiftc tools/apple-gainmap-reference.swift -o /tmp/apple-gainmap-reference
/tmp/apple-gainmap-reference /abs/path/to/image.heic /tmp/apple-reference
cargo run -p lcc-codecs --example apple_gainmap_compare -- /tmp/apple-reference
```

- `/tmp/apple-reference` must not exist. Probe accepts ≤ 32 MP 8-bit grayscale Apple maps (refuses ISO), renders extended linear Display P3 f32 RGB (`expandToHDR` false/true), writes `reference.json`, `base.rgbf32le`, `hdr.rgbf32le`, `gain.gray8`.
- `apple_gainmap_compare` reports mean/max abs error (SDR white units) and p99 rel error (0.01 floor).
- Reference inputs (`libultrahdr` CC-BY-4.0): `apple_gainmap_new.jpg` (`492a94bd…`), `apple_gainmap_old.jpg` (`2e4310a0…`). Measured max abs error < `0.000002` on macOS 26.7 / ImageIO 3.3.0.
