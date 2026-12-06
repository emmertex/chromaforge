## Performance

- **Uncompressed raws stored as one strip unpack on every core:** a 12-bit packed Nikon NEF (and any single-strip uncompressed or deflated DNG or TIFF raw) was unpacked row by row on one thread; its rows are now unpacked in parallel. On a synthetic 24 MP 12-bit strip the unpack went from 19.6 ms to 2.8 ms (best of 7, one machine, release build); 16-bit word strips were already cheap (2.6 ms to 2.1 ms). The pixels are identical.
