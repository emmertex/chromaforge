## Import, export and formats

- **Capture One import says what it left behind:** records it could not read, missing tables, albums it could not place, unused IPTC fields and other databases in the catalog folder are now listed in the result.
  - Damaged or non-UTF-8 records are counted per table, and record numbers that point nowhere are counted instead of being rounded onto another photo.
  - Credit, Source, Instructions, Job ID and Genre have no field in the library; the result says when they were filled in.
- **Capture One import:** virtual copies keep their place in a sorted album, turned photos get upright sizes, and damaged catalogs or very deep keywords are handled.
  - A catalog that lists an image twice is refused. Keywords that differ only in case are one, and nest at most 128 deep.
  - A location that is only a volume name is listed as missing.
