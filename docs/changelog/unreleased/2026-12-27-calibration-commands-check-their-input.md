## Fixes

- **The command line calibration commands check what they are given**, such as a photo that is not a flat field.
  - `calibrate-chart` on a DNG with an analogue balance no longer writes colour matrices that apply that balance twice.
  - `vignetting-calibration --save` and `--save-settings` refuse a photo that is not a flat field, as the app does; `--force` keeps a borderline one.
  - `vignetting-calibration --check` treats two photos as the same setup when the app would.
  - `calibrate-lightroom add` keeps a file it cannot read unless you pass `--replace`.
  - `calibrate-lightroom` goes through linked folders once instead of running on and on.
