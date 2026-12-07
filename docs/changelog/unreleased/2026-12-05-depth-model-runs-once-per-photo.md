## Fixes

- **The depth model runs once per photo, whatever the decode size:** `depth_model` kept its own frame and cache key (source size and strided pixels), so Lens Blur and Depth Range masks ran the model again for the preview, a 1:1 window and an export of one photo. It now takes its frame from `auto_mask::analysis_frame` and its key from `auto_mask::photo_key`, like the Subject and scene models. The Subject, scene, depth and analysis caches also share one check (`auto_mask::keep`) that drops the result of a model replaced while it ran.
