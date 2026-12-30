## Fixes

- **The command line's comparison and calibration commands never write over a photo they read.**
  - `compare --diff`, `vignetting-calibration --save` and `--save-settings`, and the calibration tools' outputs refuse a file name that is one of their inputs. Two outputs of one run can't share a name either, and names that differ only in letter case or Unicode form count as the same.
