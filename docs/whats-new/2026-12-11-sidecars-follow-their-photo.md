### Sidecars follow the right photo
- Import → Move takes a sidecar whose name differs from the photo's only in letter case, instead of leaving it on the card, and a sidecar a raw and its JPEG share goes with the raw only, so a renaming import no longer gives both a copy of it.
- Reading the JPEG of a raw + JPEG pair no longer takes the raw's metadata and edits, and on a case-sensitive disk a save merges into a sidecar spelled in another case instead of writing a second one.
- Delete from Disk finishes waiting XMP writes first, keeps another file's sidecar on a case-sensitive disk, and says when some files couldn't go to the trash.
- When a damaged catalog asks you to restore a backup, it names the newest one by date rather than the copy kept at an upgrade.
