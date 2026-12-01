## Fixes
- Export presets fail closed on privacy: an unknown Lightroom `embeddedMetadataOption` imports as no metadata (it was All) and an unreadable `removeLocationMetadata` / `removeFaceMetadata` as removed (it was dropped), each named in the import report; stored presets and prefs read the same way.
