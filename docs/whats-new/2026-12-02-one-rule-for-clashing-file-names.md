### Clashing file names are numbered by one rule
- Edit In now names an OpenEXR copy's XMP sidecar for the copy it goes with (`a-2.exr` with `a-2.xmp`), instead of reusing a free `a.xmp` that belongs beside an older copy.
- Copying a catalog's originals, publishing to a hard drive and downloading from a tethered camera now try as many numbered names as Export does, and stop with an error when every one is taken, instead of writing over a file that is there.
