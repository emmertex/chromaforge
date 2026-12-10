## Import, export and formats

- **Colour noise reduction exports the same every time:** an export now splits a photo into the same strips for colour noise reduction on every run, sized from the photo alone (#1938). The strips had followed whatever graphics memory was free, so with several photos rendering at once the same settings gave slightly different files: of 60 photos exported twice on an RTX 5070 and an RTX 4070 SUPER together, 35 differed; with fixed strips all 60 match, at the same speed.
