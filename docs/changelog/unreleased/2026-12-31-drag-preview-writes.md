## Performance

- **Fewer preview writes while dragging a slider:** the latest preview is now saved once, when the drag stops, not at every step. (#2295)
  - It is saved after the picture itself, so the two can share one file on disk.
  - Closing the app or switching library within about half a second of any full-quality edit, not only a drag, keeps the previous one.
