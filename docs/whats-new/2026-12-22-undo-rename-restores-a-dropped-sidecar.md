### Undo of a rename puts every sidecar back
- When **Rename Photos** or **Move to Folder** gave a photo a name whose XMP sidecar already held the same metadata, the old sidecar was dropped. Undo now puts it back (and leaves the sidecar that was already at the new name where it was) instead of taking that one away, and Redo and Undo again do the same. A batch that fails halfway puts such a sidecar back too.
- A companion JPEG that is filed in another folder than its raw is moved beside the raw when the raw is renamed, and Undo and Redo move it back and forth, also when the raw keeps its name.
