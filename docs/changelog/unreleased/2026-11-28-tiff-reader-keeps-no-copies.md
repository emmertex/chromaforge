## Performance

- **TIFF and raw reading memory:** the TIFF reader kept a copy of every directory it parsed, children included, for a second pointer to it, and charged none of it to its memory limit, so a value nested `d` directories deep was held `d + 2` times while a file was read. A hostile file of 16 MiB peaked at 1.5 GiB; the same values in the first directory at 273 MiB. A second pointer now parses the directory again (charged to the limits like any other), and nothing is kept aside: both cases peak at 145 MiB.
