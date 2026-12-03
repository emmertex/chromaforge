## Fixes

- **A crafted brush mask can no longer freeze a render:** the 2-million-dab limit counted dabs, not the pixels each one covers, and a brush's size was not bounded, so a sidecar stroke of 100,000 points at a large size cost about a trillion pixel visits with no way to cancel. A stroke whose stamping would pass about 4 billion pixel visits is now thinned to that budget (every other dab, then every third, and so on: the dabs of a dense path overlap, so its coverage barely changes); every normal stroke is stamped dab by dab as before.
