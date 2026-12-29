## Print, book and slideshow

- **Scripted page renders and saved creations refuse input they used to change without saying so.**
  - `print.render` and `book.render` write `.jpg`, `.png` or `.pdf` (JPEG when the name has no extension) and refuse any other extension.
  - `book.render` places a saved book's photos as its export does and warns that captions, page text and page numbers are not drawn (`book.export` draws them).
  - `creation.save` and `creation.update` refuse photo ids that aren't a list of numbers, a missing or unknown kind, and a slideshow or web document with no settings.
