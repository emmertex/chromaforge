### Rename and export clean file names the same way
- **Rename Photos** and **Export** now keep an odd extension of a catalog's file name (one holding `/`, `\`, `:` or a stray character) out of the path by one rule, so both give the same name. Before, a colon in such an extension stayed in a renamed file's name and became `_` in an exported one.
- Rename Photos, Move to Folder and Export compare names the same way for letter case and accents (`ß` and `SS`, a composed and a decomposed `é`), also when a file is only respelled.
