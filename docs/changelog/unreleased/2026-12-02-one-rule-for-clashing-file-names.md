## Fixes

- **One rule for clashing file names:** Export, Edit In, Hard Drive publishing, a catalog's copied originals and tethered downloads number a taken name the same way (`-2`, `-3`, … before the extension). The last three no longer fall back to a taken name when every number up to 999,999 is used (the copy, publish or download reports that no name is free instead of writing over the file), and an Edit In OpenEXR copy's XMP sidecar takes the copy's number.
