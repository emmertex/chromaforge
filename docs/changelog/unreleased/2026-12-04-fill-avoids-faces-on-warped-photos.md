## Fixes

- **Fill keeps off a face on a lens-corrected or keystoned photo:** the boxes that keep a content-aware Fill from copying a face were placed as if the picture were not corrected, so a strong Upright, Transform or lens correction moved the face out from under its box (further than its margin) and the fill could copy from it. The boxes now follow the face through the corrections.
