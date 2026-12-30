## Fixes

- **Selecting a very large video or TIFF no longer freezes the app** while it looks for a Fujifilm film recipe.
  - The Info panel looked for a Fujifilm film recipe by reading the whole of the selected file. It now reads only the part that can hold one, so selecting a large video or TIFF stays quick.
  - A Fujifilm raw file that is cut short still shows the recipe it holds.
