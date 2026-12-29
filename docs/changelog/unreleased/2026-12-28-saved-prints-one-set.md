## Print, book and slideshow

- Saved prints now keep one copy of their layout, so a script's change is never silently ignored
  A saved print holds its settings and builds its pages from them. Scripts edit `settings`; `pages` beside them are refused.
- Importing another library's catalog now keeps the right photos in saved Custom Package prints
- Scripts and the Print module now share one set of print templates, with the same names and pages
  - `print.render` and `creation.save` no longer know "1 Large, Letter" or "2×2 Cells, A4"; "Fine Art Mat", "4×5 Contact Sheet" and "Triptych" now lay out as they do in the module.
