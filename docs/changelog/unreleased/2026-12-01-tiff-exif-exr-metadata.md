## Export
- TIFF exports write EXIF (camera, capture time, GPS, creator, copyright, caption) in the file's own IFD0, Exif and GPS directories, as well as the XMP they already carried.
- OpenEXR exports, which hold no metadata, say per file which metadata the choice included was left out.
- HDR JPEG XL exports with Lossless on signal the PQ colour encoding instead of embedding the linear Rec. 2020 profile meant for float TIFF.
