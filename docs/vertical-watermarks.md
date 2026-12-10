# Vertical text watermarks

Enabled via `watermark.vertical = true` in export options or Export dialog. Text flows top-to-bottom per column; CR/LF or LF starts the next column to the left. Shares size, 9 anchors, horizontal/vertical insets, opacity, colour, and shadow with horizontal watermarks (existing presets default horizontal).

## Character cells

- One vertical cell = one extended grapheme cluster ([Unicode UAX #29 §3](https://www.unicode.org/reports/tr29/#Grapheme_Cluster_Boundaries)), e.g. `が` and `か` + `U+3099` produce identical layout/output with `craft-fonts` Japanese fonts. Source text is not normalized or rewritten.
- Shapes the full cluster retaining all resulting glyphs and offsets. Tries watermark faces in order, rejecting any cluster containing a missing glyph; if all faces lack it, fallback renders the first character's missing-glyph box in a single cell.
- Japanese cells use harfrust vertical shaping (`OpenType vert` substitutions + font-origin placement). Latin remains upright; Latin combining clusters shape horizontally inside their cell.
- Scope limits (not a full [JLReq](https://www.w3.org/TR/jlreq/) composer or Lightroom parity claim): no rotated Latin runs, tate-chu-yoko, ruby, kinsoku, automatic column wrapping, or mojikumi spacing.

## Tests

Coverage pixel regressions in `crates/engine/src/export.rs`: composed vs decomposed Japanese/Latin text, multi-glyph mark placement, punctuation, and right-to-left columns. Japanese font tests require `CRAFT_FONTS_DIR`; Latin/missing-font tests run unconditionally.
