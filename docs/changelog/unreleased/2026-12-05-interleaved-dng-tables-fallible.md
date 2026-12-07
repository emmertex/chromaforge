## Raw

- **A hostile height cannot abort the decode of a row-interleaved DNG:** the per-row tables of the interleave were plain allocations, 24 to 28 bytes a row beside two bytes of samples for a one-column image; they are fallible requests now, and the table of slices is gone.
