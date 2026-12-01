## Export
- Export preset import reports each preset or zip entry it skips, with its reason, in the failed list; a file whose presets were all refused, or one that lists none, now says so. A single file that holds more than the 10,000-preset limit also names the presets left out.
- Lightroom export preset import reads colour-space names the way the exporter does, so every name the exporter takes (and Lightroom's own spellings, including "sRGB IEC61966-2.1") imports as that space instead of being reported as unknown.
- Lightroom export preset import reports every setting without a counterpart by name (up to 50 per preset, then a count), including the face-tag settings, instead of dropping the ones it did not look up.
