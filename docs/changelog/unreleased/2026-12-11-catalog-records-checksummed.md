## Library

- **Damaged catalog records are caught:** every record in the catalog carries its own checksum (catalog format 28), so a record damaged on disk is left out and reported when the library opens or is imported from, rather than read as wrong data. The upgrade from an older format adds the checksums once (#1903). Thanks @blwfish for the fault-injection report.
