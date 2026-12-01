### Export file names and limits
- A file name built from a long title, creator or folder name no longer fails with "File name too long": it is cut at a whole character to fit what the disk takes (255 bytes, with room left for a number and the sidecar), and the export says which photo's name was cut.
- Rename Photos and import folder names are cut the same way, and a typed export subfolder name over 255 bytes is refused with a message.
- Exporting a photo wider or taller than 16,383 px (16,384 for lossless) as WebP, at full size or resized, now stops at once with a message naming the size and the limit, instead of failing after the whole render. The rest of the batch carries on. The manual no longer says WebP takes 65,535 px an edge.
- The Export dialog's **Start number** takes the whole range a preset or command accepts, 0 to 999,999 (it stopped at 9,999 before); 0 numbers from 1, like 1. The other numeric options are checked against the same shared ranges.
