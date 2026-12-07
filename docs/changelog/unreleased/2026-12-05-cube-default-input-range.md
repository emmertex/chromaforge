## Import, export and formats

- **A `.cube` with `LUT_3D_INPUT_RANGE 0 1` loads:** the line says the range the reader already assumes, so refusing it turned away valid files; a different range, and `LUT_IN_VIDEO_RANGE` / `LUT_OUT_VIDEO_RANGE`, are still refused with the reason.
