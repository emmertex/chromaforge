## Updater and security

- **Portable (zip) updates on Windows:** an undo that couldn't rename a previous file back still recorded the update as undone, so the next clean-up deleted the new program and the record, leaving the copy with no program, only `<file>.update-old`. Now the new file goes back to its place, the update stays recorded as unfinished (nothing is deleted, and the new version's confirm leaves it alone), and the next start puts the rest back.
