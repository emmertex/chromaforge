## Fixes

- **Mostly-missing raw files are refused above 256 MiB:** a packed or uncompressed raw strip claiming over 256 MiB of data must now be at least a quarter present (it was a sixty-fourth for uncompressed strips and no minimum for table-less packed Nikon NEF, so a 600 KB file could open as a 2 GiB black picture). Smaller truncated files still open with the missing rows black.
