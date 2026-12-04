### A `.cube` LUT that would load with wrong colours is refused, with the reason
- Import Profiles & Presets now lists a `.cube` file as failed, naming the keyword, when it declares `LUT_3D_INPUT_RANGE`, `LUT_IN_VIDEO_RANGE` or `LUT_OUT_VIDEO_RANGE` (they change what the table's numbers mean, and the table used to be applied as full range) or gives `LUT_3D_SIZE`, `DOMAIN_MIN` or `DOMAIN_MAX` twice.
- A `.cube` saved with a UTF-8 byte-order mark (a Windows editor's save) no longer fails on its first line.
