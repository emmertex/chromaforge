## Fixes

- **Background work no longer repeats at every start (#2236):** search indexing, the face scan, reading source colours and reading originals remember, per library, the photos whose picture can't be read or whose original is on a drive that isn't connected, and leave them out of later launches until the photo's file changes, it is relinked, or the library opens with the drive back. Such photos no longer pause search indexing or count as photos left to index.
