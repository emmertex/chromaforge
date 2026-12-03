## Fixes

- **A long session no longer loses the GPU for good after five far-apart resets:** the count of graphics-card recoveries only ever grew, so the sixth driver reset of a session (days apart on a laptop) left every render on the CPU until the app restarted, though each earlier one had recovered. A replacement that ran for ten minutes is forgiven; five losses close together are still the end of it.
