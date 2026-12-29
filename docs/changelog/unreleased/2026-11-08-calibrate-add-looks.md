## Develop

- **Add looks to an existing camera calibration** with `calibrate-lightroom fit --base FILE` on the command line, which keeps the calibration's colour.
  - A look is added only when it beats the file's own colour on the photos you hold out (`--hold-out`). `--since-process N` adds it for photos on that process version and newer only.
