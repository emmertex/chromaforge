# Nikon embedded distortion corrections

Reads raw SubIFD tag `0xc7d5` (`NikonNEFInfo`) into an `OpcodeList3` `WarpRectilinear` for validated bodies: Z 30, Z 5, Z 50, Z 6, Z 6II (`NIKON Z 6_2`), Z 7, Z 7II (`NIKON Z 7_2`), Z 8, Z 9, Z f, Z fc, Z5II (`NIKON Z5_2`), Z6III (`NIKON Z6_3`) and ZR (the full 3:2 image area only). Z50II is not listed: no files were available to check it.

- **Scope:** Distortion only (`0x0006` vignetting and `0x0007` lateral CA unused).
- **Default state:** Import starts a photo from these bodies with the correction on, since the camera corrects its own JPEGs and Lightroom Classic applies the built-in profile whatever its checkbox says. The record keeps this as `EmbeddedLens::on_by_default` (catalog format 32). Nothing else turns it on: a photo already in a library keeps its setting and its default through decode and Reload. A catalog import's photo whose original is not read yet (and a raw that can't be decoded yet) gets a stand-in record with no geometry, so its settings, History, snapshots and Reset have the correction from the start. The first read of the raw (Reload, Read Originals, a lens refresh or a decode) replaces it. If the file has no camera correction that starts on, the record loses its default and the switch is cleared in the current settings, History, Versions and the Before view; a lens the user picked leaves both as they are. No stand-in is given where something else turns the switch on (Lightroom's setting, a sidecar, or a default preset on a photo without develop settings). The camera is known from the file, or from the Lightroom catalog's `AgInternedExifCameraModel`. An Adobe "off" (`LensProfileEnable = 0`) is ignored for these photos; this app's own sidecars are applied as written. A DX crop on a full-frame body is read but does not start on (never checked against a camera JPEG), nor does a frame whose file states a smaller image area that can't be matched to the stored one.
- **Precedence:** as for every in-file correction, it replaces an automatic lens-database match ([lens-profiles.md](lens-profiles.md)), which would also have corrected vignetting and lateral CA. That applies to photos already in a library that have the switch on: on the ten bodies added here they move from the database profile to the camera's distortion correction. A lens picked by hand still wins.

## Data & model

Tag names (`DistortionCorrection`, `RadialDistortionCoefficient1..3`) from [ExifTool Nikon tags](https://exiftool.org/TagNames/Nikon.html); math derived by quarter-res green-channel NCC patch matching against embedded full-size camera JPEGs.

`NikonNEFInfo` header: `"Nikon\0"` + 4-byte version + TIFF stream:

| Entry | Bytes | Contents |
|---|---|---|
| `0x0005` `DistortionInfo` | 0–3 | `"0100"` |
| | 4 | Mode: `1` On (Optional), `3` On (Required); `0` (no lens), `2` (Off), others skipped |
| | 8–15 | Normalization radius (signed rational mm; `21.6` FX half-diagonal in all checked files) |
| | 16–19 | Term count (`4`) |
| | 20, 28, 36 | `k1`, `k2`, `k3` |
| | 64–71 | Frame-filling zoom `q` |
| `0x0008` | 0–3, 4–11, 12–19 | `"0100"`, optical center offset from image-area center in px (+x right, +y down; reflects IBIS sensor shift: `0` on VR lenses, up to ~100 px on Z lenses, e.g. `(−90.1, +18.6)` recorded vs `(−91.2, +17.5)` measured) |

Mapping (output → raw around optical center):
```
rho   = r_out / half diagonal of image area
r_src = r_out * (1 + k3*rho^2 + k2*rho^4 + k1*rho^6) / (1 + q)
```
DNG `WarpRectilinear` conversion follows [`sony-lens-corrections.md`](sony-lens-corrections.md) (active-area center, rescaled to farthest active-area corner).

## Verification

Full-res radial error vs embedded camera JPEG out to 0.95 half-diagonals (83 Z 6II @ 6048 px, 45 Z 8 @ 8256 px, 1 CC0 Z f; none committed):

| Lens / body | Focal | Frames | Uncorrected med / p95 | Corrected med / p95 |
|---|---:|---:|---:|---:|
| VR 70-200mm f/2.8G (FTZ, Z 6II) | 70 mm | 11 | 10.9 / 15.9 px | 0.19 / 0.57 px |
| VR 70-200mm f/2.8G (FTZ, Z 6II) | 105–140 mm | 15 | 34–42 / 38–46 px | 0.13–0.18 / 0.59–0.90 px |
| VR 70-200mm f/2.8G (FTZ, Z 6II) | 175–200 mm | 21 | 45–46 / 50–51 px | 0.10–0.18 / 0.48–0.95 px |
| NIKKOR Z 24-70mm f/4 S (Z 6II) | 70 mm | 8 | 126.4 / 141.2 px | 0.48 / 4.38 px |
| NIKKOR Z 24-70mm f/4 S (Z 6II) | 38–59 mm | 6 | 59–101 / 69–121 px | 0.36–0.76 / 4.6–6.8 px |
| NIKKOR Z 24-70mm f/4 S (Z 6II) | 33–34 mm | 4 | 32–44 / 43–53 px | 1.0–1.3 / 8.5–9.6 px |
| NIKKOR Z 24-70mm f/4 S (Z 6II) | 24 mm | 7 | 16.0 / 105.6 px | 6.90 / 23.56 px |
| NIKKOR Z 20mm f/1.8 S (Z 6II) | 20 mm | 5 | 8.2 / 53.9 px | 1.49 / 5.46 px |
| Tamron 35-150mm (Z f, CC0) | 150 mm | 1 | 70.4 px med | 0.22 px med |

- **Z 8 (8256 px):** FTZ 70-200 f/2.8G 0.14–0.21 px med (70/135/200 mm); Z 24-120 f/4 S 0.6–1.0 px med (36–120 mm), 1.5 px (24–28 mm); 14-24 f/2.8G (Auto distortion off) matches uncorrected/corrected similarly.
- **`lcc-cli render` default vs JPEG:** Z 6II 70-200 @ 200 mm 0.10 px, Z f 0.12 px, 24-70 @ 70 mm (92 px IBIS shift) 0.32 px, 24-70 @ 24 mm 8.4 px, 20 mm 1.3 px; Z 8 70-200 @ 200 mm 0.14 px, 24-120 @ 68/120 mm 0.45/0.68 px, Z 20 mm 1.8 px, 24-120 @ 24 mm 3.7 px.
- **Unmodeled Z-lens residual:** Native Z lenses show a focal-length-dependent outer-edge residual (~+22 px @ 24 mm, +8 px @ 33 mm, +3.5 px @ 70 mm at 0.7–0.9 half-diagonals), likely in encrypted `0x000e` (untouched). Readable terms still reduce 24 mm 0.7-diag error from −82 px to +25 px and 70 mm from ~−137 px to <4 px.

## Per-body check

One or two frames per body, rendered with the correction off and on and matched against the embedded camera JPEG (grayscale, half resolution, up to 81 patches, the same patches in both renders; offsets in full-size px at 2 px steps). "Outer" is patches beyond 0.6 of the half-diagonal.

| Body | Lens | Focal | Uncorrected outer med | Corrected outer med / max (all patches) |
|---|---|---:|---:|---:|
| Z 30 | Z DX 16-50mm (portrait) | 50 mm | 72 px | 2 / 6 px |
| Z 5 | Z 14-30mm f/4 S | 17.5 mm | 27 px | 7 / 10 px |
| Z 5 | Z 24-120mm f/4 S | 24 mm | 82 px | 22 / 27 px |
| Z 50 | Z DX 16-50mm | 20 mm | 24 px | 10 / 12 px |
| Z 6 | Z 24-70mm f/4 S | 52 mm | 73 px | 2 / 6 px |
| Z 6II | Z 24-200mm | 70 mm | 89 px | 0 / 4 px |
| Z 7 | F 24-70mm f/2.8G (FTZ) | 24 mm | 45 px | 1 / 18 px |
| Z 7II | F 500mm f/5.6E PF (FTZ) | 500 mm | 26 px | 0 / 0 px |
| Z 8 | Z 70-200mm f/2.8 S | 160 mm | 55 px | 0 / 0 px |
| Z 9 | Z 14-30mm f/4 S | 14 mm | 104 px | 12 / 14 px |
| Z 9 | Z 14-30mm f/4 S | 22.5 mm | 59 px | 2 / 4 px |
| Z f | Tamron 35-150mm | 150 mm | 74 px | 2 / 2 px |
| Z fc | Z DX 16-50mm | 25 mm | 76 px | 4 / 7 px |
| Z fc | Z DX 16-50mm | 50 mm | 52 px | 2 / 3 px |
| Z5II | Z 24-120mm f/4 S | 53 mm | 71 px | 4 / 6 px |
| Z5II | Z 24-120mm f/4 S | 120 mm | 84 px | 2 / 3 px |
| Z6III | Z 24-120mm f/4 S | 52 mm | 70 px | 3 / 4 px |
| ZR | Z 14-30mm f/4 S | 14 mm | 58 px | 2 / 7 px |

The DX bodies confirm that the polynomial applies to the image area's own half diagonal, although their files store the same `21.6` radius. Not checked: an FX body shooting in DX crop.

## Constraints & tests

- Skips: unvalidated bodies, an image area that is not 3:2 filling at least 95% of the active width (1:1, 16:9), unrecognized layout/radius/term count/mode, coeffs > `±1`, zoom > `±0.5`, sensor shift > `5%` of frame, non-monotonic folds before farthest corner.
- Tests (`nef_lens`): polynomial/zoom/IBIS center/rejection, `nikon_in_file_distortion_becomes_a_warp` (synthetic Z 6II decode + DNG export), `nikon_in_file_distortion_is_limited_to_validated_bodies` (Z f warped; D5100/D7000/D7500/Coolpix B700 untouched).
