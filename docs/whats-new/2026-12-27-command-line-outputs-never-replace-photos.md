### The command line never writes over a photo it reads
- `compare --diff`, `vignetting-calibration --save` and `--save-settings`, and the calibration tools' outputs refuse a file name that is one of their inputs. Two outputs of one run can't share a name either, and names that differ only in letter case or Unicode form count as the same.
