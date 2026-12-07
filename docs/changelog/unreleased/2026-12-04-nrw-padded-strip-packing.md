## Import, export and formats

- **Coolpix P7000 NRW files with a padded strip decode again as a picture:** the 32-bit-word packing of a Coolpix NRW was chosen from the strip's size divided by its rows, which a strip padded past the last row skews; those files fell back to the byte-stream packing and developed as scrambled stripes. The packing is now judged from the row's own size.
