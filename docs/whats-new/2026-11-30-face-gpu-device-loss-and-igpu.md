### Avoid driver-reset crash on integrated GPUs during face scan
- Stopped treating duplicate enumerations of an integrated GPU as a separate second card for background face compute, and stopped re-benchmarking face models on a GPU already measured slower than the CPU (issue #1735).
- Guarded window queue submission against panicking on GPU device loss so the app saves and switches renderers cleanly instead of crashing.
