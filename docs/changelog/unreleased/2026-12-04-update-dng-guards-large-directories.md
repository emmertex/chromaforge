## Fixes

- **Update DNG Preview & Metadata guards every directory it can read, however many entries it has:** the raw data and tables of a sub-directory with more than 1024 entries were not on the list of bytes the update must not touch (the first directory's own limit was applied to all of them). Directories up to the 8192 entries the reader reads are now protected whole, and a file with a directory declaring more than that is refused instead of patched.
