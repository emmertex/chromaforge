## Fixes

- **Lightroom-model brush strokes stop at the budget a caller gives them:** asking for the first few thousand dabs of a long Lightroom-model stroke (the GPU's eligibility check, the spot window) still laid up to a million per segment before cutting the stroke; it now builds only what it is asked for, as the legacy brush already did.
