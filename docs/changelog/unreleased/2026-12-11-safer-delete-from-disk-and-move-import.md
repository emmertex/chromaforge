## Fixes

- **Delete from Disk and Import → Move keep the only copy safe:** the Delete dialog trashes or removes the photos it asked about, not whatever is selected when its button is clicked; a sidecar shared by a raw and its JPEG goes to the trash only once both originals did; Import → Move waits until the import is on disk before removing the card originals; and a pre-upgrade catalog copy that reads back different refuses the upgrade (#1588). Thanks @blwfish for the review.
