# Lens profiles (lensfun)

Applies distortion, lateral CA, and vignetting corrections to raws lacking embedded corrections (DNG `OpcodeList3` or camera reader tables, see [sony-lens-corrections.md](sony-lens-corrections.md), [nikon-lens-corrections.md](nikon-lens-corrections.md)) using a user-supplied **lensfun XML database** (CC-BY-SA 3.0; not bundled; Adobe `.lcp` never used).

## Setup & Commands

**Settings ▸ Import ▸ Lens profiles** (`lens-profiles.json` in settings folder, shared across app/CLI/MCP; `$CHROMAFORGE_LENSFUN_DIR` overrides):
- **Choose Folder…:** point to lensfun `*.xml` directory (e.g., `data/db` or `/usr/share/lensfun/version_1/`).
- **Download / Update:** fetches `https://github.com/lensfun/lensfun/archive/master.tar.gz` (~3 MB), extracts only `data/db/*.xml` into `<settings>/lensfun/db` (size-capped, path-traversal checked, atomic swap after validation), cancellable in activity stack.
- **Remove:** clears config (deletes downloaded DB).
- **Commands:** `lens.db.status`, `lens.db.setDir {dir}`, `lens.db.download {wait?}`, `lens.db.downloadCancel`, `lens.db.remove`, `lens.db.refresh {ids}`, `lens.db.photo {id, lens?}`, `lens.db.list {mount?, crop?, query?, limit?, offset?}`, `app.settings {section: "lensProfiles"}`.
- `lens.db.list` filters by `mount`, `crop` (calibrated frame ≥ crop), `query` (maker/model words), returning `total`, `more`, and `≤500` entries (default `100`) with `maker`, `model`, `models`, `mounts`, `cropFactor`, `focal`, `{distortion, vignetting, tca}` (bounds-checked inputs ≤256 chars).

## Precedence (`lens_profiles::resolve_raw` / `Session::lens_match_with`)

1. File's own embedded correction (`embedded`).
2. Caller-specified lens parameter (`chosen`, no fallback to EXIF match if absent from DB).
3. Automatic EXIF match (`found`).
4. None (`noDatabase | notRaw | noLensName | notFound`).

## Matching & Math

- **EXIF matching:** Uses camera make/model (mount + crop factor, or 35 mm eq. focal length fallback) and lens model words/numbers/maker.
- **Lens specification fallback (e.g., Nikon DSLR `0x0084`):** Builds `24-70mm f/2.8` / `85mm f/1.8` from focal/aperture spec and requires an exact normalized `<model>` match without maker prefix (default lensfun DB lacks these).
- **Fixed-lens compacts (e.g., PowerShot G7 X CR2):** Matches lowercase lensfun mount name (`canonG7X`) vs. capitalized interchangeable mounts (`Canon EF`); disambiguates multiple profiles by focal range, else skips.
- **Models & interpolation:**

| Correction | Lensfun models | Interpolated over |
|---|---|---|
| Distortion | `poly3`, `poly5`, `ptlens` | Focal length (fisheye/non-rectilinear skipped) |
| Lateral CA (TCA) | `linear`, `poly3` | Focal length |
| Vignetting | `pa` | Focal length, aperture (stops), `1/d` distance (∞ when unknown) |

- **Conversion & normalisation:** Least-squares fit to DNG `WarpRectilinear` / `FixVignetteRadial` (rejected if radial error > `0.001` half-diagonal or image folds). Distortion/TCA radius 1 = half short side of calibration frame; vignetting radius 1 = corner; optical centre = image centre (`<center>` offsets ignored).
- **Sensor crop sub-windows (Nikon tag `0x001b`, `lcc_raw::sensor_window`):** For DX / 5:4 / 1:1 / 16:9 crops on full-frame sensors, `lcc_pipeline::optics::reframe_lens` evaluates the full-frame profile and rescales coefficients (`kᵢ·s²ⁱ` for distortion/TCA, `kᵢ·s^(2i+2)` for vignette, `s` = half-diagonal ratio). Fixes e.g. Z 7 5:4 (+0.46 EV vignetting / 16 px corner error on 50/1.8 S).

## Known Limits

- Raws only (rendered files omitted).
- Camera-embedded JPEGs often include in-camera distortion crop (e.g., EOS R5 C + RF24-105 f/2.8 at 77 mm is ~4.5% tighter than uncorrected raw when no lensfun profile exists; Canon in-file corrections unread).
- MakerNote focus distance unread (vignetting assumes ∞).
- No persisted manual lens-picker override on photo yet; unvalidated against real photos/external renderers (synthetic grids/profiles only).
