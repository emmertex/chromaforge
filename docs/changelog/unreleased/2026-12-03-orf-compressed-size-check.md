## Fixes

- **Damaged compressed Olympus ORF files are refused quickly:** a compressed ORF whose header named far more samples than its data could hold used to allocate about 2 GB and loop over all of them (also while only reading its header at import); it is now rejected up front, as the Nikon and Pentax decoders already did.
