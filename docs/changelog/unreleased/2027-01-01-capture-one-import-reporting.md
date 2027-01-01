## Import, export and formats

- **Capture One import says what it left behind:** records it could not read, missing tables, albums it could not place, unused IPTC fields and other databases in the catalog folder are now listed in the result.
  - Damaged or non-UTF-8 records are counted per table, and record numbers that point nowhere are counted instead of being rounded onto another photo.
  - Credit, Source, Instructions, Job ID and Genre have no field in the library; the result says when they were filled in.
- **Capture One import:** virtual copies keep their place in a sorted album, turned photos get upright sizes, and deep or repeated keywords and damaged catalogs no longer use up memory.
  - A repeated image record is refused before it multiplies the variants; shared metadata counts against the memory budget; keywords that differ only in case are one and stop at 128 levels.
  - A file or folder name that names a drive is not opened, and a location that is only a volume name is no longer looked for under the catalog's folder.
