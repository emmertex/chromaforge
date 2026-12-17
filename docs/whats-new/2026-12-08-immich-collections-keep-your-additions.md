### Immich albums: photos you add are no longer lost when the upload fails
- A photo added to an Immich album collection stays queued when the upload fails, the server refuses it (for example a shared album you may only view) or the connection is missing, and is tried again a minute later. Before, the next refresh could take it out of the collection on every device.
- The app no longer refreshes an album while photos are being sent to it, and a refresh that was cut short (a very large album, a server that returns short pages) no longer removes photos or albums from the collection.
- A photo that matches a file in Immich's trash is restored from the trash instead of being added to the album as a trashed file.
