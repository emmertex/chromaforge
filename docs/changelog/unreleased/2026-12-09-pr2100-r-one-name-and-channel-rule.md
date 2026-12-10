## Fixes

- **Point-curve presets and crop ratios:** one rule for names (accented letters compare case-insensitively, no control characters), importing reports a preset it left out, exporting leaves out what an import would refuse, and `develop.curve` takes `luma` and refuses a channel that is not a name.
