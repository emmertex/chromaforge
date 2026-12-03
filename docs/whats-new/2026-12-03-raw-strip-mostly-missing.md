### A raw file that is mostly missing is no longer opened as a huge black picture

- A Nikon NEF (or other uncompressed or packed raw) whose header describes a very large picture but whose file holds only a sliver of the data used to open as a black picture of the full size, using gigabytes of memory. Above 256 MiB of claimed data a file must now hold at least a quarter of it; a normal truncated file (a card pulled mid-write) still opens with its missing rows black, as long as an uncompressed strip holds at least a sixty-fourth of its data.
