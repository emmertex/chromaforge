### Export preset import reports what it leaves out
- Importing export presets now lists every preset it skips, with the reason: a preset with no name, with no settings, or with settings the exporter refuses, a zip entry that failed, and a zip inside a zip. A file whose presets were all refused no longer looks like an import with nothing in it.
- Lightroom export presets that name Adobe RGB (1998) Compatible, ROMM RGB, ITU-R 2020, Wide Gamut RGB or sRGB IEC61966-2.1 now import with that colour space, instead of being reported as unknown and exported as sRGB.
