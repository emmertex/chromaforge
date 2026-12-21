## Book

- **Template change keeps text and captions:** `book.template` moves typed text and photo captions to the new page's slots with the photos, and reports `droppedText` beside `unplaced`.
- **Kerning follows the text:** manual kerns are remapped through `book.text`, `book.photoText` and `book.pageText` instead of staying on the same character numbers.
- **Strict book commands:** every `book.*` command lists the parameters it accepts; unknown parameters, wrong-typed values and ids outside the command table are errors, and a swap of a cell with itself no longer empties it.
- **Saved books reopen exactly from the collection:** the layout document carries the whole book (`settings.book`); `layoutdoc::restore` and `open_saved` return it, tell a rebuilt copy from an exact one, and refuse a book from a newer build. Layout-path rendering draws the same page backgrounds as the editor.
