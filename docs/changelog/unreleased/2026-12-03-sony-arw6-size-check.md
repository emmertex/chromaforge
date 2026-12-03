## Fixes

- **Damaged Sony ARW files can no longer force gigabytes of memory:** an ARW 6 file with a tile table naming up to a billion samples and a megabyte of data would have needed about 10 GB to decode; the size is now capped at 200 million samples (134 million in the web build, whose memory is smaller) and checked against the data each tile holds.
