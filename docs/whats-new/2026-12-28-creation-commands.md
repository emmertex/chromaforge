### Scripts: page renders and saved creations

- `print.render` and `book.render` write `.jpg`, `.png` or `.pdf` (or JPEG when the name has no extension) and refuse any other extension, instead of writing JPEG under it.
- `book.render` places a saved book's photos as its export does, into the bleed and without grey boxes for empty slots, and says in its warnings that photo captions, page text and page numbers are not drawn (`book.export` draws them).
- `creation.save` and `creation.update` refuse photo ids that aren't a list of numbers, a missing or unknown kind, and a slideshow or web document with no settings, instead of saving something else. The reply says how many of the photos are no longer in the library.
