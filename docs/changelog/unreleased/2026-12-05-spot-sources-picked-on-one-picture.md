## Fixes

- **Sourceless Clone / Heal spots are picked on one picture:** `plan()` called `spots::pick_source` once per spot, each call resampling the whole source to 512 px. `spots::PickBasis` is that picture, made once per plan, and `pick_source_in` picks on it; `pick_source` is unchanged for its other callers. Measured on a 24 MP source (M1, test profile): `plan()` with 8 such spots 126 ms before, 17 ms after; with 1 spot 16 ms both.
