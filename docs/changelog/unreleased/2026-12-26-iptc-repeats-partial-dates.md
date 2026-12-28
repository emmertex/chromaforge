## Fixes

- **IPTC data in older files is read more fully:** every credited person is kept, and dates with only a year or a year and month are read.
  - A photo crediting several people in its IPTC By-line or Writer/Editor fields now keeps all of them.
  - IPTC creation dates that give only a year, or a year and month, are now read.
  - A file with a very large number of IPTC subject codes or categories no longer stalls import.
