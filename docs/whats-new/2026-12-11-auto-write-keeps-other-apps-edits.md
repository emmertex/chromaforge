### Automatic XMP writing no longer overwrites another app's change
- With Automatically Write Changes into XMP on, editing a photo whose sidecar another app (such as Lightroom) changed since it was last read leaves that sidecar alone and marks the photo as a metadata conflict, instead of putting the old values back over the other app's.
- A sidecar written by a retry after a network folder comes back now counts as in step, so it no longer shows a false conflict.
