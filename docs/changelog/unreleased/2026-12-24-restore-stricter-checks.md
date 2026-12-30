## Library

- **Restoring a backup checks more before it changes anything:** a backup with a missing file is refused, and publish services can't attach to other albums.
  - A backup that has lost a file its manifest lists is now refused, and **Restore** shows the same refusal before you press it.
  - Publish services (and what was published), and an import still being finished, are set aside with the rest when the backup has no copy of them, so they can't attach to other albums or photos.
  - A restore is refused, with the folder named, when sync or publish records it must set aside sit behind a link to another folder. It used to leave them in place without a word.
  - The same goes for a linked `genfill/` folder holding generative fills of photos added since a backup that has none.
  - Restoring now says when the catalog's settings can't be read and go back to their defaults, and keeps your side column widths.
