### Place names: stricter checks and clearer errors
- The downloaded place-name archive is now checked against its stored checksum, only the file named is taken from it (not a similarly named one), and an archive with a comment that happens to look like an archive footer is read correctly.
- A place-name file that is damaged, too large, not valid text, or a folder in place of a file is reported by name instead of quietly giving blank states or country codes, and the distance to the nearest town is a whole number of metres again.
- Searching for a place with an empty or over-long text, or with a geocoding server address that does not end in `/reverse`, now says so instead of reporting "no place found".
