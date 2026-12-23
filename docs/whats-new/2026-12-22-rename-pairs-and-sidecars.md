### Renaming and moving raw + JPEG pairs
- Renaming a raw + JPEG pair now takes its shared XMP sidecar along, instead of leaving an old copy behind that Undo could put back beside the raw.
- Undo and Redo work again for a renamed pair that has a virtual copy.
- A companion JPEG that was deleted, or whose folder you renamed or moved in the app, no longer stops **Rename Photos** or **Move to Folder**.
- **Rename Photos** numbers past a name whose XMP sidecar belongs to another file, and **Move to Folder** moves nothing and names the sidecar.
