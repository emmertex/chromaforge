## Fixes

- **Sony lossless ARW files with a damaged tile report it:** a file with a corrupt or missing tile used to open with a silently black region; the whole file is now refused with the tile's error, as the downsized Sony files already were.
