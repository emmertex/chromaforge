### A restore that stops part-way is safer to finish or undo
- Finishing, rolling back and undoing a restore now refuse when a folder they would move files through has become a link to somewhere else. Put the real folder back and try again.
- **Roll Back** now works for a restore that stopped after something else wrote into the catalog's folder, and a finish that can't go on says to roll back instead.
- After a restore, faces, taught objects, device sync and the focus scan read the restored catalog's files. Before, what was in memory from before the restore could be written back over them.
- What a Lightroom import remembers is set aside when the backup has no copy of it, so a second import can't add photos to unrelated albums.
- Plug-in fields filled in for photos the restored catalog does not have are set aside, so newly imported photos don't show them. Undoing the restore brings them back. If the app stops right after a restore, they are set aside when the catalog is next opened, as long as no photo has been added since.
