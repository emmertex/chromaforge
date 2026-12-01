## Fixes
- Exporting a raw photo as a DNG now reads it with the raw decoder chosen for its camera (Auto, built-in or LibRaw), as every other read does. It always used the built-in decoder before, so a camera set to LibRaw, or one only LibRaw can read, was exported from a different picture than the one shown.
