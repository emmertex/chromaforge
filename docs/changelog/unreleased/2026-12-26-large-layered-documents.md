## Import, export and formats

- **Very large layered documents are written as PSB:** Open as Layers, Edit In and Merge to Layers no longer fail when a PSD can't hold the document.
  - Open as Layers, Edit In and Merge to Layers now write a `.psb` file when a PSD cannot hold the document: a side over 30,000 pixels, or layers over 4 GiB. Before, a stack with that much layer data failed after rendering every photo, and a document that was already a PSB inside could be named `.psd`.
  - Where a layered document is transparent, the merged image underneath is now white, so a viewer that ignores transparency no longer shows black there.
  - A PSD or PSB coming back from an editor is matched to its source photo by its own XMP, not by another XMP packet stored earlier in the file.
