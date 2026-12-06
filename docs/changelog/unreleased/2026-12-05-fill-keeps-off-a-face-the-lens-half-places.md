## Fixes

- **A face that a strong warp places only in part keeps its avoid box:** `genpatch::avoid_boxes` dropped a face when any corner of its grown box could not be placed; it now maps the box through `Frame::photo_rect_in_output` (sides walked, like `patch_boxes`) and keeps the placed part, and drops a face only when none of it is placed. Tests cover both, and the whole-output box of a patch the warp cannot place completely.
