## Fixes

- **Damaged Canon CR3 files are refused instead of opening as grey:** a CR3 whose header named up to 200 million samples with empty data planes allocated over a gigabyte and decoded "successfully" to a flat picture; it now needs a plausible amount of coded data for the size it claims (the generic TIFF path already had this rule).
