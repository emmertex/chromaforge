## Fixes

- **Damaged Samsung and Olympus raw files no longer allocate before checking their data:** a compressed Samsung SRW whose header named a very large picture reserved about 4 GB (twice) before reading its first byte, and a two-field Olympus ORF reserved gigabytes for its row table; both now check the data first. A Samsung 32773 row of over two million columns could also overflow an integer and stop the app in a debug build.
