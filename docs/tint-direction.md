# Global Tint direction

Negative (left) Tint adds green; positive (right) adds magenta, matching `Track::Tint` (`crates/develop/src/controls.rs`), the slider track endpoints (`crates/ui-egui/src/widgets.rs`), local mask tint (`crates/pipeline/src/finish.rs`), Lightroom, and the DNG spec (issue #188). Applies to global WB across all file types.

## Math & pipeline

- `temp_tint_to_xy` defines the **source illuminant** removed by Bradford adaptation: adding magenta to output requires a greener source illuminant (positive Duv).
- Forward: `Duv = +tint / TINT_SCALE`; inverse: `tint = +Duv * TINT_SCALE`.
- `wb_matrix_for` feeds both CPU and GPU; RAW white-point inference, auto WB, and WB picker use the inverse conversion. Local mask tint and calibration shadow tint are unchanged. Render-cache version bumped to invalidate stale cache entries.

## Verification

- `tint_negative_is_green_and_positive_is_magenta` (18% neutral patch): previously Tint `-50` produced magenta sRGB `[129, 113, 128]` (`R, B > G`). Asserts output direction for rendered sources, relative-WB RAW, and calibrated RAW with nonzero As Shot; auto/picker test verifies correcting a green patch returns positive Tint.
- Commands (no private samples required):
  ```sh
  cargo test -p lcc-pipeline tint_ -- --nocapture
  cargo test -p lcc-gpu --test it equivalence::tint_directions -- --nocapture
  cargo test -p lcc-color cct
  ```

## Existing edits compatibility

- Pre-fix saved non-zero custom Tint values (catalog, presets, history) render with inverted green/magenta shift (no migration rewrite).
- As Shot, Auto, and computed presets are unaffected; Lightroom XMP `crs:Tint` values now render with Lightroom's sign.
