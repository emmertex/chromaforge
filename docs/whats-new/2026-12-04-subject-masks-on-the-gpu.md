### Subject and scene masks on the graphics card
- Subject, Background and the EoMT scene masks (Sky, Water, Vegetation, People) now run on the graphics card on Windows, Linux and macOS, with the same masks as before. In a 60-photo export with a Subject mask, the subject model took about 2 s per photo on the graphics card instead of about 14 s on the processor, and the export finished almost four times sooner.
- With two graphics cards, each card loads its own copy of the model. When a card cannot run it, the next card or the processor takes over.
