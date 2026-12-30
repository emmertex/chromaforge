## Fixes

- **A DNG with an impossible as-shot white point opens in sensible colour.**
  - A DNG whose as-shot white point is not a real colour now falls back to its other white-balance tags instead of rendering wildly.
