### Side columns of Book, Print, Slideshow, Web and Map are panels
- The blocks in the side columns of Book, Print, Slideshow and Web, and Map's right column, are panels like Library's and Develop's: each has the panel header that folds it, a header menu that shows and hides the panels of its side (with Solo Mode, Expand All Panels and Collapse All Panels), and a place in **Window ▸ Sidebar Sections**.
- Drag a header to move a panel; each module keeps its own order for each side, saved with the catalog. Scripts and agents reach them with `panel.show` and `panel.order` (new groups `book.left`, `book.right`, `print.left`, `print.right`, `slideshow.left`, `slideshow.right`, `web.right` and `map.right`).
- What each block holds and does is unchanged.
