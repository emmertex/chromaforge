## Fixes

- **Converted DNGs as bright as their raws under a raw-only calibration:** a Lightroom calibration fitted on raws alone (CR2, NEF, ARW…) already holds the camera's baseline exposure in its tone, so a converted DNG of that camera now drops its own `BaselineExposure` under it instead of counting it twice. On a Canon EOS 6D the DNGs had rendered about 0.25 EV (+4 to +6 L*) brighter than their CR2s (#1485). The `.dcp` files `calibrate-lightroom` writes now carry this and the raw baseline. Refit an older calibration to get it.
