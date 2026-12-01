### Very long export file names are cut instead of failing
- A file name built from a long title, creator or folder name no longer fails with "File name too long": it is cut at a whole character to fit what the disk takes (255 bytes, with room left for a number and the sidecar), and the export says which photo's name was cut.
- Rename Photos and import folder names are cut the same way, and a typed export subfolder name over 255 bytes is refused with a message.
