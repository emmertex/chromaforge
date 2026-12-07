## Fixes

- **Convert to DNG no longer refuses a raw whose green channel clips below its stated white level:** the check that the written DNG holds the same raw data compared it with a read of the DNG that raises clipped colours to the white level, so a Nikon body whose white comes from the data (D600, D610, D5000 and others) could be told "doesn't hold the same raw data" and the conversion refused, with the raw kept. The check now compares the samples as stored.
