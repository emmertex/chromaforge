## New

- **Scores in XMP sidecars:** `library.xmpPreferences {writeAnalysis}` (Settings ▸ XMP sidecars, off by default) writes Image Quality Scanner and Assisted Culling scores as `lc:quality*`, `lc:cullScore`, `lc:suggestedStars` and related properties. They are read back on import and Read Metadata from File, and never written into exports (#1769).
