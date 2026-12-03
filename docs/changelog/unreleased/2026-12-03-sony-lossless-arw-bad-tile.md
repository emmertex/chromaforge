## Fixes

- **Sony lossless ARW files with a damaged tile report it:** a file with a corrupt or missing tile used to open with a silently black region; the whole file is now refused with the tile's error, as the downsized Sony files already were. A lossless ARW that is cut short (a copy that stopped part-way, a card pulled mid-write) or whose tile holds a smaller picture than its place in the grid is refused the same way instead of opening with a black region; the file used to open with whatever the other tiles held.
