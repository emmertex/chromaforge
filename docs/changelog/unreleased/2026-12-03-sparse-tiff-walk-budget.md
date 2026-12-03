## Fixes

- **A crafted TIFF can no longer keep the header scan busy for minutes:** the scan that works out which parts of a raw file to read walked up to 1024 directories of 8192 entries with 4096 `SubIFDs` values each; it now stops, and reads the whole file instead, after 65,536 entries or 65,536 `SubIFDs` values in all (as the main TIFF reader already did).
