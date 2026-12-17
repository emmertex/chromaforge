### The slideshow tells what went wrong without stopping an export, and what it cannot draw
- When a slideshow export ends with a warning (music that cannot be read leaves the movie silent), the message that says it ended carries it, also for an export started from the Slideshow menu.
- The Slideshow module's preview now says when the backdrop picture cannot be used, instead of showing a slide the export would refuse.
- `exportPdf`, `exportJpeg` and `exportVideo` refuse a `format` that is not theirs (`exportPdf {format: "jpeg"}`) and a video's `format` that names another codec than `codec`; before, the first was ignored and the second overwrote it.
