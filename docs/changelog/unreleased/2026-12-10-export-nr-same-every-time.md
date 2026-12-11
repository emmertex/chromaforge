## Import, export and formats

- **Colour noise reduction exports the same every time:** it now gives identical pixels however much graphics memory is free (#1938). It works through a photo in strips sized to that memory, and each strip size rounded a little differently, so the same settings could give slightly different files from one export to the next. An export short of memory now takes a narrow strip on the graphics card, two to four times quicker than the processor it used before (45 MP photo).
