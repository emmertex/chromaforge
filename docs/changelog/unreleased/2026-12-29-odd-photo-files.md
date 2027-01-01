## Fixes

- A pipe or an oversized file where a photo should be is now refused by the commands that read a whole photo, instead of stalling the app.
- A BigTIFF that is still being copied is now waited for, like other TIFF files.
- A browsed photo whose only edit is its country code is no longer forgotten.
