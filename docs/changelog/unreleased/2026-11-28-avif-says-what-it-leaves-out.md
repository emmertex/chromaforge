## Import, export and formats

- **AVIF exports report the metadata they can't hold:** the AVIF writer embeds Exif only, so each AVIF file whose policy includes XMP-only metadata (title, keywords, place names, contact, usage terms, rating, label, some camera details) now carries a warning naming them in the export's result.
