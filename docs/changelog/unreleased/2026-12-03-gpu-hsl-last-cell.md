## Fixes

- **HSL curves look the same on the graphics card as on the processor at the red end:** with a curve point near the right edge, the graphics card's render drifted by several levels in a narrow band of rose-red hues because it read the curve's last table cell differently from the processor. It now reads it the same way.
