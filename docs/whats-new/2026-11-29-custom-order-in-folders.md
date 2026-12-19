### Custom Order in folders
- Put a folder's photos in the order you want, as in a collection (issue #1583). Choose a folder in Folders that shows
  only its own photos (nothing below it, or Show Photos in Subfolders off), pick View → Sort → Custom Order (or the
  sort menu in the bottom bar), then drag photos in the grid or along the filmstrip; a line shows where they land.
  Dragging in another sort switches to Custom Order. The order is saved with the folder and follows it when the
  folder is renamed or moved; photos imported later go at the end, and Rename `{seq}` and export number a selection
  by it. A folder shown with the photos of the folders inside it has no one order: turn Show Photos in Subfolders
  off to order its own photos. Agents: `folder.orderPhotos`, `folder.setPhotoOrder`,
  `library.sort {"key": "custom"}`. Libraries saved with it can't be opened by older versions (catalog format 23).
