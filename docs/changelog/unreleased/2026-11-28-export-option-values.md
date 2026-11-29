## Import, export and formats

- **Export parameters accept what the export reads:** the check on `app.export`'s parameters kept its own lists of values, which had drifted from what the export reads: `videoFormat: mp4` or `mov` and a `destinationMode` with spaces around it were refused though the export reads them, and a TIFF preset using PackBits compression was refused when its options were sent back, or read as ZIP. Each parameter is now checked by the same reading the export uses; `tiffCompression` takes `packBits` too.
